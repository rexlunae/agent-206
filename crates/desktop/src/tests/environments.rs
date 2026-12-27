//! Sealed environments: the main window's list of them, and the window of
//! one, which holds nothing of it unless it is unlocked.
use super::{Driver, answering, click, draw, open, paste, press, settle, words};
use crate::environments::Seal;
use crate::environments::window::{EnvironmentWindow, Outside};
use crate::gateway::{Gateway, Link};
use crate::places::{Place, Section};
use crate::sample::{Sample, SharedVault};
use crate::vault::Broker;
use a206_core::{Command, ErrorKind, ErrorReport, Id, RunState, app};
use a206_runtime::environments::{Ask, EnvironmentState};
use a206_vault_channel::{Code, Failure};
use gpui_kit::base::Root;
use gpui_kit::component::WindowExt as _;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, TestAppContext, VisualTestContext, Window, px, size};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

const SECURITY: Place = Place::Settings(Section::Security);

/// What was asked of `vault` about its environments since the last call.
fn asked(vault: &SharedVault) -> Vec<Ask> {
    std::mem::take(&mut vault.borrow_mut().asked)
}

/// The environments of `vault`: one that is unlocked, and one that is not.
fn both(vault: &SharedVault) -> [EnvironmentState; 2] {
    let known = vault.borrow().environments.clone();
    let [open, shut] = known.try_into().unwrap();
    assert!(open.unlocked && !shut.unlocked);
    [open, shut]
}

fn refusal() -> Failure {
    Failure {
        code: Code::Other,
        report: ErrorReport::new(ErrorKind::Unavailable, words()),
    }
}

/// Write a new code of the user's app, and send it.
fn confirm(cx: &mut VisualTestContext, vault: &SharedVault) {
    assert!(cx.debug_bounds("Authenticator code").is_some());
    let code = words();
    {
        let mut vault = vault.borrow_mut();
        vault.code = code.clone();
        vault.used = false;
    }
    paste(cx, &code);
    press(cx, "enter");
}

fn has_dialog(cx: &mut VisualTestContext) -> bool {
    cx.update(|window, cx| window.has_active_dialog(cx))
}

#[gpui_kit::test]
fn the_main_window_lists_changes_locks_and_deletes_them(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let vault = sample.vault.clone();
    let [unlocked, locked] = both(&vault);
    let name = |of: &str, known: &EnvironmentState| -> &'static str {
        format!("{of}{}", known.record.draft.name).leak()
    };
    let mut driver = open(sample, SECURITY, cx);
    // Its window is another program's, which asks to unlock it.
    driver.click(name("Open ", &locked));
    assert_eq!(vault.borrow().opened, [locked.record.id]);
    assert_eq!(asked(&vault), []);
    // Locking needs no proof of who it is.
    vault.borrow_mut().once = true;
    assert!(!driver.shows(name("Lock ", &locked)));
    driver.click(name("Lock ", &unlocked));
    assert_eq!(asked(&vault), [Ask::Lock(unlocked.record.id)]);
    assert!(!driver.shows("Lock all"), "none is unlocked");
    // Another one's name is refused, whatever its case.
    driver.click(name("more:", &locked));
    driver.click("menu:Edit…");
    driver.press("secondary-a");
    driver.paste(&unlocked.record.draft.name.to_uppercase());
    driver.press("enter");
    assert_eq!(asked(&vault), []);
    let mut draft = locked.record.draft.clone();
    draft.name = words();
    draft.color = "red".to_owned();
    draft.lock_minutes = 1;
    driver.press("secondary-a");
    driver.paste(&draft.name);
    driver.click("Red");
    driver.click("Minutes until it locks");
    driver.press("secondary-a");
    driver.paste("241");
    driver.press("enter");
    assert_eq!(asked(&vault), [], "that is too long");
    driver.press("secondary-a");
    driver.paste("1");
    driver.press("enter");
    let id = locked.record.id;
    assert_eq!(asked(&vault), [Ask::Change(id, draft.clone())]);
    driver.settle();
    // Deleting asks first, and then who it is.
    driver.click(format!("more:{}", draft.name).leak());
    driver.click("menu:Delete…");
    driver.confirm();
    driver.settle();
    assert_eq!(asked(&vault), []);
    confirm(driver.cx, &vault);
    assert_eq!(asked(&vault), [Ask::Delete(id)]);
    driver.settle();
    assert!(!driver.shows(format!("Open {}", draft.name).leak()));
}

#[gpui_kit::test]
fn a_new_environment_opens_once_the_user_confirmed(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let vault = sample.vault.clone();
    let mut driver = open(sample, SECURITY, cx);
    let create = |driver: &mut Driver<'_>| {
        driver.click("New environment…");
        let name = words();
        driver.paste(&name);
        driver.press("enter");
        name
    };
    // Turning back leaves the form as it was.
    let name = create(&mut driver);
    assert_eq!(asked(&vault), []);
    driver.press("escape");
    driver.settle();
    assert!(driver.shows("Create and open"));
    driver.press("enter");
    confirm(driver.cx, &vault);
    driver.settle();
    let made = vault.borrow().environments.last().cloned().unwrap();
    assert_eq!(made.record.draft.name, name);
    let (draft, id) = (made.record.draft.clone(), made.record.id);
    assert_eq!(asked(&vault), [Ask::Create(draft), Ask::Unlock(id)]);
    assert_eq!(vault.borrow().opened, [id]);
    assert!(!has_dialog(driver.cx));
    // One that cannot be unlocked is there all the same, to be opened later.
    {
        let mut vault = vault.borrow_mut();
        vault.once = true;
        vault.status.step_up_active = false;
    }
    let name = create(&mut driver);
    confirm(driver.cx, &vault);
    driver.settle();
    let refused = refusal();
    vault.borrow_mut().refuses = Some(refused.clone());
    confirm(driver.cx, &vault);
    driver.settle();
    assert!(!has_dialog(driver.cx));
    assert!(driver.shows(format!("Open {name}").leak()));
    assert_eq!(vault.borrow().opened.len(), 1);
    let failure = driver
        .gateway
        .read_with(driver.cx, |gateway, _| gateway.failure.clone());
    assert_eq!(failure.unwrap().report, refused.report);
}

/// The gateway of a made-up environment.
struct Within {
    sample: RefCell<Option<Sample>>,
    reopened: Rc<Cell<usize>>,
}

impl Outside for Within {
    fn gateway(&self, seal: Seal, cx: &mut App) -> Entity<Gateway> {
        let sample = self.sample.take().unwrap();
        cx.new(|_| sample.within(seal))
    }

    fn claim(&self, _: &Window, _: &mut Context<EnvironmentWindow>) {}

    fn reopen(&self) {
        self.reopened.set(self.reopened.get() + 1);
    }
}

/// The window of an environment.
struct Opened<'a> {
    cx: &'a mut VisualTestContext,
    window: Entity<EnvironmentWindow>,
    reopened: Rc<Cell<usize>>,
}

/// The window of environment `id`, which holds `sample` and whose key the
/// vault `main` has.
fn window<'a>(
    main: &SharedVault,
    id: Id,
    sample: Sample,
    cx: &'a mut TestAppContext,
) -> Opened<'a> {
    opened(main, id, sample, false, cx)
}

/// That window, in place of one that a lock ended if `after_lock` is set.
fn opened<'a>(
    main: &SharedVault,
    id: Id,
    sample: Sample,
    after_lock: bool,
    cx: &'a mut TestAppContext,
) -> Opened<'a> {
    cx.update(gpui_kit::init);
    let reopened = Rc::new(Cell::new(0));
    let within = Within {
        sample: RefCell::new(Some(sample)),
        reopened: reopened.clone(),
    };
    let main = Broker::Sample(main.clone());
    let mut opened = None;
    let handle = {
        let opened = &mut opened;
        cx.open_window(size(px(1280.), px(1000.)), move |window, cx| {
            let view =
                cx.new(|cx| EnvironmentWindow::new(main, id, within, after_lock, window, cx));
            *opened = Some(view.clone());
            Root::new(view, window, cx)
        })
    };
    let cx = VisualTestContext::from_window(handle.into(), cx).into_mut();
    draw(cx);
    // A dialog that opens by itself shows a draw later.
    draw(cx);
    Opened {
        cx,
        window: opened.unwrap(),
        reopened,
    }
}

impl Opened<'_> {
    /// The workspace on the environment, while it is unlocked.
    fn inside(&mut self) -> Driver<'_> {
        let workspace = self.window.read_with(self.cx, |window, _| {
            window.inside().expect("it is unlocked").clone()
        });
        Driver {
            gateway: workspace.read_with(self.cx, |inside, _| inside.shell.gateway.clone()),
            workspace,
            cx: self.cx,
        }
    }

    fn is_open(&mut self) -> bool {
        self.window
            .read_with(self.cx, |window, _| window.inside().is_some())
    }

    /// Let the window hear how the main vault stands.
    fn wait(&mut self, seconds: u64) {
        self.cx
            .executor()
            .advance_clock(Duration::from_secs(seconds));
        draw(self.cx);
    }
}

#[gpui_kit::test]
fn a_window_holds_nothing_of_a_locked_environment(cx: &mut TestAppContext) {
    let main = Sample::new().vault;
    let [_, locked] = both(&main);
    let id = locked.record.id;
    let mut window = window(&main, id, Sample::new(), cx);
    // It asks by itself, and once.
    assert!(!window.is_open());
    press(window.cx, "escape");
    settle(window.cx);
    window.wait(10);
    assert!(!has_dialog(window.cx));
    assert!(window.cx.debug_bounds("sidebar").is_none());
    assert_eq!(asked(&main), []);
    // A refusal shows in place.
    click(window.cx, "Unlock…");
    main.borrow_mut().refuses = Some(refusal());
    confirm(window.cx, &main);
    settle(window.cx);
    assert!(!window.is_open());
    // Who it is was proven a moment ago.
    click(window.cx, "Unlock…");
    assert_eq!(asked(&main), [Ask::Unlock(id)]);
    window.wait(2);
    assert!(window.is_open() && !has_dialog(window.cx));
    assert!(window.cx.debug_bounds("sidebar").is_some());
    // Its own button locks it, and nothing of it stays.
    click(window.cx, "Lock");
    assert_eq!(asked(&main).last(), Some(&Ask::Lock(id)));
    window.wait(2);
    assert!(!window.is_open());
    assert_eq!(window.reopened.get(), 1);
    assert!(window.cx.debug_bounds("sidebar").is_none());
}

#[gpui_kit::test]
fn a_window_that_a_lock_left_waits_to_be_asked(cx: &mut TestAppContext) {
    let main = Sample::new().vault;
    let [_, locked] = both(&main);
    let id = locked.record.id;
    let mut window = opened(&main, id, Sample::new(), true, cx);
    window.wait(10);
    assert!(!window.is_open() && !has_dialog(window.cx));
    // It opens as any other once the user wants it.
    click(window.cx, "Unlock…");
    confirm(window.cx, &main);
    assert_eq!(asked(&main), [Ask::Unlock(id)]);
    window.wait(2);
    assert!(window.is_open());
}

#[gpui_kit::test]
fn a_window_closes_when_the_main_vault_no_longer_vouches(cx: &mut TestAppContext) {
    for broken in [false, true] {
        let main = Sample::new().vault;
        let [unlocked, _] = both(&main);
        let mut window = window(&main, unlocked.record.id, Sample::new(), cx);
        // It was unlocked already: nothing to ask.
        assert!(window.is_open() && !has_dialog(window.cx));
        if broken {
            main.borrow_mut().environments.clear();
        } else {
            main.borrow_mut().lock();
        }
        window.wait(2);
        assert!(!window.is_open());
        assert_eq!(window.reopened.get(), 1);
    }
}

#[gpui_kit::test]
fn a_locked_main_vault_is_unlocked_first(cx: &mut TestAppContext) {
    let main = Sample::new().vault;
    let [_, locked] = both(&main);
    main.borrow_mut().lock();
    let mut window = window(&main, locked.record.id, Sample::new(), cx);
    let (password, code) = {
        let main = main.borrow();
        (main.password.clone(), main.code.clone())
    };
    assert!(window.cx.debug_bounds("Password").is_some());
    paste(window.cx, &password);
    press(window.cx, "enter");
    paste(window.cx, &code);
    press(window.cx, "enter");
    settle(window.cx);
    window.wait(2);
    // The password proved who it is.
    assert_eq!(asked(&main), [Ask::Unlock(locked.record.id)]);
    window.wait(2);
    assert!(window.is_open());
}

#[gpui_kit::test]
fn only_the_user_keeps_an_environment_unlocked(cx: &mut TestAppContext) {
    let main = Sample::new().vault;
    let [unlocked, _] = both(&main);
    let id = unlocked.record.id;
    let mut window = window(&main, id, Sample::new(), cx);
    window.wait(60);
    window.inside().snapshot(|snapshot| {
        for thread in &mut snapshot.threads {
            thread.updated_at += 1;
        }
    });
    assert_eq!(asked(&main), [], "no one was there");
    press(window.cx, "a");
    assert_eq!(asked(&main), [Ask::Input(id)]);
    press(window.cx, "b");
    click(window.cx, "environment-name");
    assert_eq!(asked(&main), [], "it was told a moment ago");
    window.wait(5);
    click(window.cx, "environment-name");
    assert_eq!(asked(&main), [Ask::Input(id)]);
    window.wait(5);
    let at = window.cx.debug_bounds("sidebar").unwrap().center();
    window.cx.simulate_event(gpui_kit::ScrollEvent {
        position: at,
        ..Default::default()
    });
    assert_eq!(asked(&main), [Ask::Input(id)]);
    // Near the lock the band says so, with a way to stay.
    assert!(window.cx.debug_bounds("Stay unlocked").is_none());
    main.borrow_mut().environments[0].locks_in = Some(30);
    window.wait(5);
    click(window.cx, "Stay unlocked");
    assert!(asked(&main).contains(&Ask::Input(id)));
    window.wait(2);
    assert!(window.cx.debug_bounds("Stay unlocked").is_none());
}

#[gpui_kit::test]
fn an_environment_shows_only_what_its_gateway_keeps(cx: &mut TestAppContext) {
    let main = Sample::new().vault;
    let [unlocked, _] = both(&main);
    let mut sample = Sample::new();
    let finished = sample.finished;
    answering(&mut sample, |_| None);
    let mut window = window(&main, unlocked.record.id, sample, cx);
    let mut inside = window.inside();
    for place in super::every_place() {
        inside.go(place);
        let shown = inside
            .workspace
            .read_with(inside.cx, |workspace, _| workspace.place);
        assert_eq!(shown == place, place.is_in(true), "{place:?}");
    }
    // An agent that asks for one of the others is told so.
    let shell = inside
        .workspace
        .read_with(inside.cx, |workspace, _| workspace.shell.clone());
    inside
        .cx
        .update(|window, cx| shell.show(app::Place::Downloads, None, window, cx));
    inside.draw();
    let failure = inside
        .gateway
        .read_with(inside.cx, |gateway, _| gateway.failure.clone());
    assert_eq!(failure.unwrap().report.kind, ErrorKind::Unavailable);
    inside.go(SECURITY);
    for gone in ["New environment…", "Turn off…", "Lock all"] {
        assert!(!inside.shows(gone), "{gone}");
    }
    assert!(inside.shows("Add a key…"));
    inside.go(Place::Settings(Section::Connections));
    assert!(!inside.shows("Import…"));
    // An extension's files are not sealed, and neither are a coding agent's.
    inside.go(Place::Extensions);
    assert!(!inside.shows("Install an extension"));
    inside.click("MCP servers");
    assert!(inside.shows("Add a server"));
    inside.go(Place::Chat(Some(finished)));
    inside.click("Provider");
    assert!(inside.shows("menu:Work account"));
    assert!(!inside.shows("menu:Claude Code"));
    inside.press("escape");
    inside.click("Context widget");
    assert!(inside.shows("Save limits"));
    assert!(!inside.shows("Coding-agent backend"));
    inside.press("escape");
    let now = inside
        .workspace
        .read_with(inside.cx, |workspace, cx| workspace.now(cx));
    for act in now.acts() {
        assert!(now.has(&act), "{act:?}");
    }
    // Only an unlock starts its gateway again.
    inside.gateway.update(inside.cx, |gateway, cx| {
        gateway.link = Link::Stopped;
        cx.notify();
    });
    inside.draw();
    assert!(inside.shows("environment-gateway-gone"));
}

#[gpui_kit::test]
fn what_a_lock_stopped_goes_on_only_when_the_user_says_so(cx: &mut TestAppContext) {
    let main = Sample::new().vault;
    let [unlocked, _] = both(&main);
    let mut sample = Sample::new();
    let finished = sample.finished;
    let threads = &mut sample.snapshot.threads;
    threads.retain(|thread| thread.id == finished);
    threads[0].stopped_by_lock = true;
    threads[0].state = RunState::Failed;
    threads[0].error = Some(refusal().report);
    let mut window = window(&main, unlocked.record.id, sample, cx);
    let mut inside = window.inside();
    for place in [Place::Home, Place::Chat(Some(finished))] {
        inside.go(place);
        assert_eq!(inside.sent(), [], "it was not asked for");
        inside.click("Continue");
        let sent = inside.sent_once();
        assert!(
            matches!(sent, Command::Send { thread, .. } if thread == finished),
            "{sent:?}"
        );
    }
    // Its next run is on.
    inside.snapshot(|snapshot| snapshot.threads[0].stopped_by_lock = false);
    assert!(!inside.shows("Continue"));
    // A folder of the user's own is not sealed, and the form says so.
    inside.go(Place::Projects);
    inside.click("New project");
    assert!(inside.shows("folder-not-sealed"));
}
