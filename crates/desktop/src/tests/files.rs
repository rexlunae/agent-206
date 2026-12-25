//! Files & git: the tree, the changes, and the file beside them.
use super::{Driver, answering, open, words};
use crate::places::Place;
use crate::sample::Sample;
use a206_core::files::GitDiff;
use a206_core::{Command, ErrorKind, ErrorReport, Reply};
use gpui_kit::TestAppContext;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const MAIN: &str = "crates/desktop/src/main.rs";

/// Record what the page reads beside the snapshot.
fn listening(sample: &mut Sample) -> Rc<RefCell<Vec<Command>>> {
    let heard = Rc::new(RefCell::new(vec![]));
    let log = heard.clone();
    answering(sample, move |command| {
        log.borrow_mut().push(command.clone());
        None
    });
    heard
}

fn page(cx: &mut TestAppContext) -> (Driver<'_>, Rc<RefCell<Vec<Command>>>) {
    let mut sample = Sample::new();
    let heard = listening(&mut sample);
    (open(sample, Place::Files(None), cx), heard)
}

#[gpui_kit::test]
fn a_folder_is_read_when_it_opens(cx: &mut TestAppContext) {
    let (mut driver, heard) = page(cx);
    let listed = |heard: &RefCell<Vec<Command>>| {
        let heard = heard.take().into_iter();
        let paths = heard.filter_map(|command| match command {
            Command::ListFiles { path, .. } => Some(path),
            _ => None,
        });
        paths.collect::<Vec<_>>()
    };
    assert_eq!(listed(&heard), [""]);
    assert!(driver.shows("file:README.md"));
    assert!(!driver.shows("file:.git/"), "Git's own folder is listed");
    assert!(!driver.shows("file:docs/status.md"));
    driver.click("file:docs/");
    assert_eq!(listed(&heard), ["", "docs"]);
    assert!(driver.shows("file:docs/status.md"));
    // Closed again, it is not read any more.
    driver.click("file:docs/");
    assert!(!driver.shows("file:docs/status.md"));
    assert_eq!(listed(&heard), [""]);
}

#[gpui_kit::test]
fn a_file_opens_beside_the_tree(cx: &mut TestAppContext) {
    let (mut driver, heard) = page(cx);
    let read = |heard: &RefCell<Vec<Command>>, wanted: &str| {
        let heard = heard.take();
        heard
            .iter()
            .any(|command| matches!(command, Command::ReadDocument { path, .. } if path == wanted))
    };
    driver.click("file:Cargo.toml");
    assert!(read(&heard, "Cargo.toml"));
    assert!(!driver.shows("Rendered"));
    driver.click("file:README.md");
    assert!(read(&heard, "README.md"));
    // Markdown is shown as it reads, or as it is written.
    assert!(driver.shows("Rendered") && driver.shows("Source"));
    driver.click("Source");
    // A folder opens without closing the file.
    driver.click("file:docs/");
    assert!(driver.shows("Source"));
}

#[gpui_kit::test]
fn a_change_shows_what_differs_where_it_was_made(cx: &mut TestAppContext) {
    let (mut driver, heard) = page(cx);
    driver.click("Changes");
    driver.click("Staged:crates/desktop/src/main.rs");
    let compared = |heard: &RefCell<Vec<Command>>| {
        let heard = heard.take().into_iter();
        let asked = heard.filter_map(|command| match command {
            Command::GitDiff { path, staged, .. } => Some((path, staged)),
            _ => None,
        });
        asked.collect::<Vec<_>>()
    };
    assert_eq!(compared(&heard), [(MAIN.to_owned(), true)]);
    // It has more changes, not staged yet, and the file has both.
    driver.click("Not staged");
    assert_eq!(compared(&heard), [(MAIN.to_owned(), false)]);
    driver.click("Side by side");
    driver.click("File");
    assert!(!driver.shows("Side by side"));
    // One that was renamed is compared with what it was.
    driver.click("Staged:scripts/build.sh");
    assert!(driver.shows("Was"));
    let last = heard.borrow().last().cloned();
    let from = Some("scripts/make.sh".to_owned());
    assert!(matches!(last, Some(Command::GitDiff { from: old, .. }) if old == from));
    // One that was deleted is only a change.
    driver.click("Not staged:docs/old-status.md");
    assert!(!driver.shows("File"));
}

#[gpui_kit::test]
fn a_folder_git_does_not_track_opens_in_the_tree(cx: &mut TestAppContext) {
    let (mut driver, _) = page(cx);
    driver.click("Changes");
    driver.click("Not tracked:notes/");
    assert!(driver.shows("file:notes/ideas.txt"));
}

/// A change that is committed meanwhile leaves the file.
#[gpui_kit::test]
fn a_change_that_is_gone_shows_the_file(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    let committed = Rc::new(Cell::new(false));
    let now = committed.clone();
    answering(&mut sample, move |command| match command {
        Command::GitStatus { .. } if now.get() => Some(Reply::Text("## main\n".to_owned())),
        _ => None,
    });
    let mut driver = open(sample, Place::Files(None), cx);
    driver.click("Changes");
    driver.click("Staged:crates/desktop/src/main.rs");
    assert!(driver.shows("Side by side"));
    committed.set(true);
    driver.click("Refresh");
    driver.draw();
    assert!(!driver.shows("Side by side") && !driver.shows("Staged"));
}

/// The project's folder is read once in a while during a run, whose journal
/// grows all the time.
#[gpui_kit::test]
fn a_run_does_not_read_the_disk_all_the_time(cx: &mut TestAppContext) {
    let (mut driver, heard) = page(cx);
    let asked = |heard: &RefCell<Vec<Command>>| {
        let heard = heard.take();
        let status = |command: &&Command| matches!(command, Command::GitStatus { .. });
        heard.iter().filter(status).count()
    };
    assert_eq!(asked(&heard), 1);
    for _ in 0..5 {
        driver.snapshot(|snapshot| snapshot.last_event += 1);
    }
    assert_eq!(asked(&heard), 0);
    for _ in 0..3 {
        driver.settle();
    }
    assert_eq!(asked(&heard), 1);
}

#[gpui_kit::test]
fn a_project_without_a_repository_still_has_files(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let site = sample.snapshot.projects[1].id;
    let mut driver = open(sample, Place::Files(Some(site)), cx);
    assert!(driver.shows("file:index.html"));
    driver.click("file:style.css");
    driver.click("Changes");
    assert!(!driver.shows("Side by side"));
    // Another project's files take their place.
    driver.go(Place::Projects);
    let app = driver
        .gateway
        .read_with(driver.cx, |g, _| g.snapshot.projects[0].id);
    driver.go(Place::Files(Some(app)));
    driver.click("Files");
    assert!(driver.shows("file:README.md") && !driver.shows("file:index.html"));
}

/// What cannot be shown says so, and a comparison that is not one is shown as
/// it came.
#[gpui_kit::test]
fn odd_answers_are_shown_for_what_they_are(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    let odd = words();
    answering(&mut sample, move |command| match command {
        Command::GitDiff { staged: true, .. } => Some(Reply::Diff(GitDiff {
            text: odd.clone(),
            binary: false,
            truncated: true,
        })),
        Command::GitDiff { .. } => Some(Reply::Error(ErrorReport::new(
            ErrorKind::Internal,
            odd.clone(),
        ))),
        _ => None,
    });
    let mut driver = open(sample, Place::Files(None), cx);
    driver.click("Changes");
    driver.click("Staged:crates/desktop/src/main.rs");
    assert!(driver.shows("As it came") && driver.shows("Cut"));
    driver.click("Not staged:docs/status.md");
    assert!(driver.shows("This cannot be shown") && !driver.shows("Cut"));
    driver.click("Files");
    driver.click("file:docs/");
    driver.click("file:docs/logo.png");
    assert!(driver.shows("This cannot be shown"));
    driver.click("file:docs/");
    driver.click("file:target/");
    driver.click("file:target/.keep");
    assert!(driver.shows("Empty file"));
}

#[gpui_kit::test]
fn a_picture_that_changed_has_no_text_to_compare(cx: &mut TestAppContext) {
    let (mut driver, _) = page(cx);
    driver.click("Changes");
    driver.click("Not staged:docs/logo.png");
    assert!(driver.shows("Not text"));
}
