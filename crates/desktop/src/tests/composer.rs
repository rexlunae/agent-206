//! Writing a message: what is offered while typing, and commands.
use super::{Driver, answering, open, words};
use crate::places::Place;
use crate::sample::Sample;
use a206_core::{
    AttachedPaths, CodingBackend, Command, ErrorKind, ErrorReport, Id, ImageAttachment, ImageType,
    Mode, PathKind, PathSuggestion, Reply, RunState, Thread,
};
use gpui_kit::TestAppContext;
use std::cell::RefCell;
use std::rc::Rc;

/// A window on the finished conversation of `sample`, ready to type in.
fn writing(sample: Sample, cx: &mut TestAppContext) -> (Driver<'_>, Id) {
    let id = sample.finished;
    let mut driver = open(sample, Place::Chat(Some(id)), cx);
    driver.click("Message");
    driver.sent();
    (driver, id)
}

fn change(driver: &mut Driver, id: Id, change: impl FnOnce(&mut Thread)) {
    driver.snapshot(|snapshot| {
        let mut threads = snapshot.threads.iter_mut();
        change(threads.find(|thread| thread.id == id).unwrap());
    });
}

/// What is written in the open conversation.
fn written(driver: &mut Driver, id: Id) -> String {
    let workspace = driver.workspace.clone();
    let drafts = workspace.read_with(driver.cx, |workspace, cx| {
        workspace.chat.read(cx).drafts(cx)
    });
    drafts
        .get(&id)
        .map_or_else(String::new, |draft| draft.text.clone())
}

#[gpui_kit::test]
fn a_command_is_completed_with_tab_and_run_with_enter(cx: &mut TestAppContext) {
    let (mut driver, id) = writing(Sample::new(), cx);
    driver.paste("/ren");
    assert!(driver.shows("offer:/rename title"));
    driver.press("tab");
    assert_eq!(written(&mut driver, id), "/rename ");
    let title = words();
    driver.paste(&title);
    driver.press("enter");
    let renamed = Command::RenameThread { id, title };
    assert_eq!(driver.sent_once(), renamed);
    assert_eq!(written(&mut driver, id), "");
}

#[gpui_kit::test]
fn a_command_with_nothing_to_add_runs_from_the_list(cx: &mut TestAppContext) {
    let (mut driver, id) = writing(Sample::new(), cx);
    driver.paste("/com");
    driver.press("enter");
    assert_eq!(driver.sent_once(), Command::CompactThread { thread: id });
    driver.paste("/com");
    driver.click("offer:/compact");
    assert_eq!(driver.sent_once(), Command::CompactThread { thread: id });
}

#[gpui_kit::test]
fn the_arrows_choose_and_escape_closes_the_list(cx: &mut TestAppContext) {
    let (mut driver, id) = writing(Sample::new(), cx);
    driver.paste("/mode ");
    driver.press("down down up tab");
    let second = Mode::ALL[1].label();
    assert_eq!(written(&mut driver, id), format!("/mode {second}"));
    driver.press("secondary-a backspace");
    driver.paste("/mode ");
    // Up from the first is the last.
    driver.press("up tab");
    let last = Mode::ALL.last().unwrap().label();
    assert_eq!(written(&mut driver, id), format!("/mode {last}"));
    driver.press("enter");
    assert!(matches!(
        driver.sent_once(),
        Command::ConfigureThread { id: thread, mode, .. }
            if thread == id && mode == *Mode::ALL.last().unwrap()
    ));

    driver.paste("/re");
    driver.press("escape");
    assert!(!driver.shows("offer:/rename title"));
    driver.press("secondary-a backspace");
    driver.paste("/re");
    assert!(driver.shows("offer:/rename title"));
}

#[gpui_kit::test]
fn tab_leaves_the_message_when_nothing_is_offered(cx: &mut TestAppContext) {
    let (mut driver, id) = writing(Sample::new(), cx);
    let words = words();
    driver.paste(&words);
    driver.press("tab");
    driver.cx.simulate_input("elsewhere");
    assert_eq!(written(&mut driver, id), words);
    driver.press("shift-tab");
    driver.press("end");
    driver.cx.simulate_input(" here");
    assert_eq!(written(&mut driver, id), format!("{words} here"));
}

#[gpui_kit::test]
fn a_model_typed_takes_over_from_a_coding_agent(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    let model = sample.snapshot.catalogs[0].models[0].clone();
    answering(&mut sample, |command| {
        matches!(command, Command::ConfigureThread { .. }).then_some(Reply::Ok)
    });
    let (mut driver, id) = writing(sample, cx);
    change(&mut driver, id, |thread| {
        thread.backend = CodingBackend::Acp
    });
    driver.paste(&format!("/model {}", model.name));
    driver.press("enter");
    let sent = driver.sent();
    assert!(
        sent.iter().any(|command| matches!(command,
            Command::SetBackend { thread, backend: CodingBackend::Native, .. } if *thread == id)),
        "{sent:?}"
    );
}

#[gpui_kit::test]
fn a_command_that_cannot_run_says_why_and_is_kept(cx: &mut TestAppContext) {
    let (mut driver, id) = writing(Sample::new(), cx);
    let typed = format!("/model {}", words());
    driver.paste(&typed);
    driver.press("enter");
    assert_eq!(driver.sent(), []);
    assert_eq!(written(&mut driver, id), typed);
    assert!(driver.shows("refused-command"));
    driver.press("backspace");
    assert!(!driver.shows("refused-command"));
}

#[gpui_kit::test]
fn new_and_fork_open_their_dialogs(cx: &mut TestAppContext) {
    let (mut driver, id) = writing(Sample::new(), cx);
    driver.paste("/fork");
    driver.press("enter");
    driver.press("enter");
    assert!(matches!(
        driver.sent_once(),
        Command::ForkThread { source, .. } if source == id
    ));
    driver.settle();
    driver.click("Message");
    driver.paste("/new");
    driver.press("enter");
    assert!(driver.shows("New chat"));
    assert_eq!(written(&mut driver, id), "");
}

#[gpui_kit::test]
fn enter_adds_to_a_response_that_runs(cx: &mut TestAppContext) {
    let (mut driver, id) = writing(Sample::new(), cx);
    change(&mut driver, id, |thread| {
        thread.state = RunState::Running;
        thread.backend = CodingBackend::Native;
    });
    let text = words();
    driver.paste(&text);
    driver.press("enter");
    assert_eq!(driver.sent_once(), Command::Steer { thread: id, text });
    // Refused, as no gateway is behind the sample; commands still run.
    driver.press("secondary-a backspace");
    driver.paste("/stop");
    driver.press("enter");
    assert_eq!(driver.sent_once(), Command::CancelRun { thread: id });
}

#[gpui_kit::test]
fn a_file_is_attached_with_the_keyboard_or_by_its_path(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    let found = format!("{}.md", words().replace(' ', "-"));
    let path = found.clone();
    answering(&mut sample, move |command| match command {
        Command::SuggestPaths { .. } => Some(Reply::PathSuggestions(vec![PathSuggestion {
            path: path.clone(),
            kind: PathKind::File,
        }])),
        _ => None,
    });
    let (mut driver, id) = writing(sample, cx);
    driver.paste("Read @");
    driver.sent();
    driver.press("enter");
    let attached = |command: &Command, path: &str| {
        matches!(command, Command::AttachPaths { thread, paths, .. }
            if *thread == id && *paths == [path.to_owned()])
    };
    assert!(attached(&driver.sent_once(), &found));
    driver.press("secondary-a backspace");
    driver.paste("/attach notes/today.md");
    driver.press("enter");
    assert!(attached(&driver.sent_once(), "notes/today.md"));
    // Refused, so what was typed is back.
    assert_eq!(written(&mut driver, id), "/attach notes/today.md");
}

#[gpui_kit::test]
fn an_image_the_gateway_lost_is_taken_off(cx: &mut TestAppContext) {
    let image = |name: &str| ImageAttachment {
        name: format!("{name}.png"),
        media_type: ImageType::Png,
        digest: Id::new_v4().simple().to_string().repeat(2),
        size: 1,
    };
    let (kept, lost) = (image("kept"), image("lost"));
    let images = vec![kept.clone(), lost.clone()];
    let restarted = Rc::new(RefCell::new(false));
    let mut sample = Sample::new();
    let gone = restarted.clone();
    answering(&mut sample, move |command| match command {
        Command::AttachPaths { .. } => Some(Reply::AttachedPaths(AttachedPaths {
            attachments: vec![],
            images: images.clone(),
        })),
        Command::ReadImage { digest } if *gone.borrow() && *digest == lost.digest => {
            Some(Reply::Error(ErrorReport::new(ErrorKind::NotFound, words())))
        }
        Command::ReadImage { .. } => Some(Reply::ImageData(vec![0])),
        _ => None,
    });
    for catalog in &mut sample.snapshot.catalogs {
        for model in &mut catalog.models {
            model.image_input = Some(true);
        }
    }
    let (mut driver, _) = writing(sample, cx);
    driver.paste("/attach pictures");
    driver.press("enter");
    driver.sent();
    let send = |driver: &mut Driver| {
        driver.click("Message");
        driver.press("enter");
        match driver.sent_once() {
            Command::Send { images, .. } => images.len(),
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(send(&mut driver), 2);
    // The images are there; it was refused for another reason.
    assert_eq!(send(&mut driver), 2);
    *restarted.borrow_mut() = true;
    assert_eq!(send(&mut driver), 2);
    assert!(driver.shows("attachment-errors"));
    assert_eq!(send(&mut driver), 1);
}
