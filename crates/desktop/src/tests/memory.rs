//! Memory: a project's notes, searching them and adding one.
use super::{Driver, answering, open, words};
use crate::places::Place;
use crate::sample::Sample;
use a206_core::extension::Value;
use a206_core::{Capability, Command, Reply};
use gpui_kit::TestAppContext;

impl Driver<'_> {
    /// The memory tool run since the last call, and what it was given.
    fn tool(&mut self) -> (String, Vec<(String, Value)>) {
        match self.sent_once() {
            Command::CallTool {
                extension,
                tool,
                args,
                ..
            } => {
                assert_eq!(extension, "agent206.memory");
                (tool, args.into_iter().collect())
            }
            other => panic!("{other:?}"),
        }
    }
}

#[gpui_kit::test]
fn notes_are_found_by_their_words(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), Place::Memory(None), cx);
    assert!(driver.shows("note:MEMORY.md") && driver.shows("note:memory/people/reviewers.md"));
    // The first is open already, as it reads.
    assert!(driver.shows("Rendered"));
    driver.click("Search notes");
    driver.paste("rail");
    assert!(driver.shows("note:MEMORY.md"), "typing has not rested yet");
    driver.settle();
    assert!(driver.shows("hit:memory/decisions.md:9"));
    assert!(!driver.shows("note:MEMORY.md"));
    driver.click("hit:memory/decisions.md:9");
    // Without words, every note is there again.
    driver.click("Search notes");
    driver.press("secondary-a backspace");
    driver.settle();
    assert!(driver.shows("note:MEMORY.md"));
}

#[gpui_kit::test]
fn a_note_is_added_to_the_file_that_is_open(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    answering(&mut sample, |command| match command {
        Command::CallTool { tool, .. } if tool == "memory_save" => Some(Reply::Text(String::new())),
        _ => None,
    });
    let mut driver = open(sample, Place::Memory(None), cx);
    driver.click("note:memory/people/reviewers.md");
    driver.click("Add note");
    let note = words();
    driver.paste(&note);
    driver.press("secondary-enter");
    driver.key("tab");
    driver.press("enter");
    let given = [("path", "memory/people/reviewers.md"), ("text", &note)];
    let given = given.map(|(name, value)| (name.to_owned(), Value::Str(value.to_owned())));
    assert_eq!(driver.tool(), ("memory_save".to_owned(), given.to_vec()));
    driver.settle();
    assert!(!driver.shows("File"), "the form is still open");
}

#[gpui_kit::test]
fn what_the_extension_may_not_do_is_not_offered(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    let mut plugins = sample.snapshot.plugins.iter_mut();
    let memory = plugins.find(|plugin| plugin.id == "agent206.memory");
    memory.unwrap().granted = [Capability::ReadWorkspace].into();
    let mut driver = open(sample, Place::Memory(None), cx);
    driver.click("Add note");
    assert!(!driver.shows("Note"), "the form opened");
    driver.click("Search notes");
    driver.paste("rail");
    driver.settle();
    assert!(!driver.shows("note:MEMORY.md"));
    driver.snapshot(|snapshot| {
        let mut plugins = snapshot.plugins.iter_mut();
        let memory = plugins.find(|plugin| plugin.id == "agent206.memory");
        memory.unwrap().enabled = false;
    });
    // The notes are files, which need no permission to be read here.
    assert!(!driver.shows("Search notes") && driver.shows("note:MEMORY.md"));
    // Also after coming back to the page, with words still written.
    driver.go(Place::Extensions);
    driver.go(Place::Memory(None));
    driver.settle();
    assert!(driver.shows("note:MEMORY.md"));
    driver.click("Turn it on…");
    assert!(driver.shows("Enabled"));
}

#[gpui_kit::test]
fn a_project_may_remember_nothing(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let site = sample.snapshot.projects[1].id;
    let mut driver = open(sample, Place::Memory(Some(site)), cx);
    assert!(!driver.shows("Rendered"));
    driver.click("Add note");
    assert!(driver.shows("Note"));
}
