//! Importing what another tool was set up with, step by step.
use super::{Driver, open};
use crate::places::{Place, Section};
use crate::sample::Sample;
use a206_core::imports::{Selection, Tool};
use a206_core::{Command, app};
use gpui_kit::TestAppContext;
use std::collections::BTreeSet;
use std::path::Path;

const PROVIDERS: Place = Place::Settings(Section::Connections);

impl Driver<'_> {
    /// Read what RustyClaw left in its usual folder.
    fn read_rustyclaw(&mut self) {
        self.click("Import…");
        self.click("RustyClaw");
        self.click("Next");
        let Command::PreviewImport { source } = self.sent_once() else {
            panic!("not read");
        };
        assert_eq!(source, Path::new(Tool::RustyClaw.usual_folder()));
    }
}

#[gpui_kit::test]
fn what_can_be_added_is_opted_into_explicitly(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), PROVIDERS, cx);
    driver.read_rustyclaw();
    // Nothing is preselected: pressing Import before choosing sends nothing.
    driver.click("Import");
    assert_eq!(driver.sent(), []);
    // What is there already or cannot work here cannot be picked.
    driver.click("import:Work account");
    driver.click("import:Lab gateway");
    driver.press("enter");
    let Command::ApplyImport { selection, .. } = driver.sent_once() else {
        panic!("not imported");
    };
    let only = Selection {
        providers: BTreeSet::from([0]),
        messengers: BTreeSet::new(),
    };
    assert_eq!(selection, only);
    assert!(driver.shows("Set up…"));
    driver.click("Done");
    driver.settle();
    assert!(!driver.shows("Done"));
}

#[gpui_kit::test]
fn nothing_picked_is_nothing_to_import(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), PROVIDERS, cx);
    driver.read_rustyclaw();
    driver.click("Import");
    assert_eq!(driver.sent(), []);
    driver.click("Back");
    driver.click("Codex");
    driver.click("Next");
    let Command::PreviewSourceImport { tool, .. } = driver.sent_once() else {
        panic!("not read");
    };
    assert_eq!(tool, Tool::Codex);
}

#[gpui_kit::test]
fn an_agent_that_asks_for_an_import_gets_the_dialog_opened(cx: &mut TestAppContext) {
    let place = app::Place::Import;
    let mut sample = Sample::new();
    let asking = sample.asking;
    let mut threads = sample.snapshot.threads.iter_mut();
    let thread = threads.find(|thread| thread.id == asking).unwrap();
    let request = &mut thread.app_requests[0].request;
    request.place = place.name().to_owned();
    request.changes.clear();
    let mut driver = open(sample, Place::Inbox, cx);
    driver.click(format!("Open {}", place.label()).leak());
    driver.draw();
    assert!(driver.shows("Settings folder"));
}
