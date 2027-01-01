//! The window driven as a user drives it: real pages in a headless window,
//! real clicks and keys, and the commands they send.
mod agents;
mod chat;
mod commands;
mod composer;
mod dialogs;
#[cfg(unix)]
mod environments;
mod extensions;
mod files;
mod gateways;
mod general;
mod graphs;
mod helpers;
mod imports;
mod joshua;
mod layout;
mod memory;
mod messengers;
mod providers;
mod schedules;
mod search;
mod vault;
mod watchers;
mod work;

use crate::app::Workspace;
use crate::gateway::{Gateway, Link};
use crate::places::{Place, RAIL, Section};
use crate::sample::Sample;
use crate::ui::{Colors, Shades as _, Tone};
use a206_core::folders::{FolderAnswer, FolderLifetime};
use a206_core::prompts::PromptAnswer;
use a206_core::{
    ApprovalDecision, CodingBackend, Command, ErrorKind, ErrorReport, GatewayPhase, GatewayReport,
    Id,
};
use future_css_gpui::{Contrast, Design, Palette, Scheme, Theme};
use gpui_kit::base::Root;
use gpui_kit::{
    AppContext, ClipboardItem, Entity, Hsla, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers,
    TestAppContext, VisualTestContext, px, size,
};
use std::rc::Rc;

/// A word nothing else says.
fn words() -> String {
    Id::new_v4().simple().to_string()
}

/// Have the sample's gateway also answer what `answer` does.
fn answering(sample: &mut Sample, answer: impl Fn(&Command) -> Option<a206_core::Reply> + 'static) {
    let rest = sample.answers.clone();
    sample.answers = Rc::new(move |command| answer(command).or_else(|| rest(command)));
}

/// A window on a sample, and what drives it.
struct Driver<'a> {
    cx: &'a mut VisualTestContext,
    gateway: Entity<Gateway>,
    workspace: Entity<Workspace>,
}

fn open(sample: Sample, place: Place, cx: &mut TestAppContext) -> Driver<'_> {
    open_on(sample.gateway(), place, cx)
}

/// A window on `gateway`.
fn open_on(gateway: Gateway, place: Place, cx: &mut TestAppContext) -> Driver<'_> {
    cx.update(gpui_kit::init);
    let gateway = cx.new(|_| gateway);
    let mut workspace = None;
    let window = {
        let gateway = gateway.clone();
        let workspace = &mut workspace;
        cx.open_window(size(px(1280.), px(1600.)), move |window, cx| {
            let view = cx.new(|cx| {
                let mut view = Workspace::new(gateway, window, cx);
                view.open(place, window, cx);
                view
            });
            *workspace = Some(view.clone());
            Root::new(view, window, cx)
        })
    };
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    let mut driver = Driver {
        cx,
        gateway,
        workspace: workspace.unwrap(),
    };
    driver.draw();
    driver
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// Let a dialog that was closed leave the screen.
fn settle(cx: &mut VisualTestContext) {
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    draw(cx);
}

/// Click the middle of the control marked `label`.
fn click(cx: &mut VisualTestContext, label: &'static str) {
    let bounds = cx
        .debug_bounds(label)
        .unwrap_or_else(|| panic!("{label:?} is not on the page"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    draw(cx);
}

/// Type `text` where the focus is, as a paste: every key redraws.
fn paste(cx: &mut VisualTestContext, text: &str) {
    cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
    press(cx, "secondary-v");
}

fn press(cx: &mut VisualTestContext, keys: &str) {
    cx.simulate_keystrokes(keys);
    draw(cx);
}

impl Driver<'_> {
    fn draw(&mut self) {
        draw(self.cx);
    }

    fn settle(&mut self) {
        settle(self.cx);
    }

    /// Press and let go of `key`, as a focused button needs.
    fn key(&mut self, key: &'static str) {
        let keystroke = Keystroke::parse(key).unwrap();
        self.cx.simulate_event(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        self.cx.simulate_event(KeyUpEvent { keystroke });
        self.draw();
    }

    /// Agree to what the open question asks; Cancel has the focus.
    fn confirm(&mut self) {
        self.cx.simulate_keystrokes("tab");
        self.key("enter");
    }

    fn go(&mut self, place: Place) {
        let workspace = self.workspace.clone();
        self.cx.update(|window, cx| {
            workspace.update(cx, |workspace, cx| workspace.open(place, window, cx));
        });
        self.draw();
    }

    fn click(&mut self, label: &'static str) {
        click(self.cx, label);
    }

    fn shows(&mut self, label: &'static str) -> bool {
        self.cx.debug_bounds(label).is_some()
    }

    /// The commands sent since the last call.
    fn sent(&mut self) -> Vec<Command> {
        self.gateway
            .update(self.cx, |gateway, _| std::mem::take(&mut gateway.sent))
    }

    /// The one command sent since the last call.
    fn sent_once(&mut self) -> Command {
        let mut sent = self.sent();
        assert_eq!(sent.len(), 1, "{sent:?}");
        sent.remove(0)
    }

    fn paste(&mut self, text: &str) {
        paste(self.cx, text);
    }

    fn press(&mut self, keys: &str) {
        press(self.cx, keys);
    }

    /// Change the snapshot as the gateway would.
    fn snapshot(&mut self, change: impl FnOnce(&mut a206_core::Snapshot)) {
        self.gateway.update(self.cx, |gateway, cx| {
            change(std::rc::Rc::make_mut(&mut gateway.snapshot));
            cx.notify();
        });
        self.draw();
    }
}

fn every_place() -> Vec<Place> {
    RAIL.iter()
        .flat_map(|group| group.places.iter().copied())
        .chain(Section::ALL.map(Place::Settings))
        .collect()
}

#[gpui_kit::test]
fn every_page_draws_with_and_without_anything_to_show(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let conversations: Vec<Place> = sample
        .snapshot
        .threads
        .iter()
        .map(|thread| Place::Chat(Some(thread.id)))
        .collect();
    let mut driver = open(sample, Place::Home, cx);
    for place in every_place().into_iter().chain(conversations.clone()) {
        driver.go(place);
    }
    driver.snapshot(|snapshot| *snapshot = a206_core::Snapshot::default());
    for place in every_place().into_iter().chain(conversations) {
        driver.go(place);
    }
    for link in [
        Link::NotSetUp(None),
        Link::Connecting,
        Link::Stopped,
        Link::Offline(None),
    ] {
        driver.gateway.update(driver.cx, |gateway, cx| {
            gateway.link = link;
            gateway.loaded = false;
            cx.notify();
        });
        driver.go(Place::Home);
        driver.go(Place::Settings(Section::Gateway));
    }
}

#[test]
fn a_page_is_found_by_the_name_it_shows() {
    for place in every_place() {
        let name = match place {
            Place::Settings(section) => format!("settings:{}", section.label()),
            place => place.label().to_owned(),
        };
        assert_eq!(Place::named(&name), Some(place), "{name}");
    }
}

#[gpui_kit::test]
fn enter_sends_a_message_and_a_refusal_gives_it_back(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let finished = sample.finished;
    let mut driver = open(sample, Place::Chat(Some(finished)), cx);
    let words = Id::new_v4().simple().to_string();
    driver.cx.simulate_input(&words);
    driver.cx.simulate_keystrokes("shift-enter");
    driver.cx.simulate_input("second line");
    // Not drawn or run yet: the answer has not come back.
    driver.cx.simulate_keystrokes("enter");
    let text = format!("{words}\nsecond line");
    let sent = driver.sent();
    assert!(
        matches!(&sent[..], [Command::Send { thread, text: sent, .. }]
            if *thread == finished && *sent == text),
        "{sent:?}"
    );
    // No gateway is behind the sample, so the message was refused: the
    // words are back in the field and the banner says why.
    driver.draw();
    assert!(
        driver
            .gateway
            .read_with(driver.cx, |gateway, _| gateway.failure.is_some())
    );
    driver.cx.simulate_keystrokes("enter");
    let again = driver.sent();
    assert!(
        matches!(&again[..], [Command::Send { text: sent, .. }] if *sent == text),
        "{again:?}"
    );
}

#[gpui_kit::test]
fn a_running_conversation_keeps_the_draft(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let approving = sample.approving;
    let mut driver = open(sample, Place::Chat(Some(approving)), cx);
    // Only Agent 206's own responses take more while they run.
    driver.snapshot(|snapshot| {
        for thread in &mut snapshot.threads {
            thread.backend = CodingBackend::Acp;
        }
    });
    driver.cx.simulate_input("wait for it");
    driver.cx.simulate_keystrokes("enter");
    assert_eq!(driver.sent(), vec![]);
    driver.snapshot(|snapshot| {
        for thread in &mut snapshot.threads {
            thread.state = a206_core::RunState::Complete;
        }
    });
    driver.cx.simulate_keystrokes("enter");
    let sent = driver.sent();
    assert!(
        matches!(&sent[..], [Command::Send { text, .. }] if text == "wait for it"),
        "{sent:?}"
    );
}

#[gpui_kit::test]
fn a_conversation_with_an_acp_agent_needs_no_model(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    let finished = sample.finished;
    for thread in &mut sample.snapshot.threads {
        thread.model = None;
    }
    let mut driver = open(sample, Place::Chat(Some(finished)), cx);
    driver.cx.simulate_input("hello");
    driver.cx.simulate_keystrokes("enter");
    assert_eq!(driver.sent(), vec![]);
    driver.snapshot(|snapshot| {
        for thread in &mut snapshot.threads {
            thread.backend = CodingBackend::Acp;
        }
    });
    driver.cx.simulate_keystrokes("enter");
    let sent = driver.sent();
    assert!(
        matches!(&sent[..], [Command::Send { text, .. }] if text == "hello"),
        "{sent:?}"
    );
}

#[gpui_kit::test]
fn an_approval_is_answered_once_for_the_call_it_shows(cx: &mut TestAppContext) {
    for (place, label, decision) in [
        ("chat", "Allow once", ApprovalDecision::Approve),
        ("inbox", "Deny", ApprovalDecision::Deny),
    ] {
        let mut sample = Sample::new();
        let approving = sample.approving;
        // The folder request also has a Deny; only the approval is under test.
        sample.snapshot.threads.retain(|t| t.id == approving);
        let approval = sample.snapshot.threads[0].approvals[0].clone();
        let place = match place {
            "inbox" => Place::Inbox,
            _ => Place::Chat(Some(approving)),
        };
        let mut driver = open(sample, place, cx);
        driver.click(label);
        assert_eq!(
            driver.sent(),
            vec![Command::ResolveApproval {
                thread: approving,
                approval: approval.id,
                digest: approval.digest,
                decision,
            }]
        );
    }
}

#[gpui_kit::test]
fn a_question_takes_a_suggestion_or_the_users_own_words(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    let asking = sample.asking;
    sample.snapshot.threads.retain(|t| t.id == asking);
    let thread = &mut sample.snapshot.threads[0];
    // The open question alone, so its field and buttons are the only ones.
    thread.prompts.retain(|prompt| prompt.other);
    thread.folder_requests.clear();
    thread.app_requests.clear();
    let prompt = thread.prompts[0].id;
    let mut driver = open(sample, Place::Inbox, cx);
    // Nothing written: nothing to send.
    driver.click("Send answer");
    assert_eq!(driver.sent(), vec![]);
    driver.click("answer-field");
    // Too much written: it says so and keeps the words.
    let long = "a".repeat(a206_core::prompts::MAX_ANSWER + 1);
    driver
        .cx
        .write_to_clipboard(ClipboardItem::new_string(long));
    driver.cx.simulate_keystrokes("secondary-v");
    driver.draw();
    assert!(driver.shows("answer-refusal"));
    driver.cx.simulate_keystrokes("enter");
    assert_eq!(driver.sent(), vec![]);
    driver.cx.simulate_keystrokes("secondary-a");
    let answer = Id::new_v4().simple().to_string();
    driver.cx.simulate_input(&answer);
    driver.draw();
    driver.click("Send answer");
    assert_eq!(
        driver.sent(),
        vec![Command::AnswerPrompt {
            thread: asking,
            prompt,
            answer: PromptAnswer::Text { text: answer },
        }]
    );
}

#[gpui_kit::test]
fn a_folder_is_granted_for_as_long_as_the_button_says(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    let asking = sample.asking;
    sample.snapshot.threads.retain(|t| t.id == asking);
    let thread = &mut sample.snapshot.threads[0];
    thread.prompts.clear();
    thread.app_requests.clear();
    let request = thread.folder_requests[0].id;
    let mut driver = open(sample, Place::Inbox, cx);
    let grant = |write, lifetime| Command::AnswerFolderRequest {
        thread: asking,
        request,
        answer: FolderAnswer::Grant { write, lifetime },
    };
    driver.click("Allow for 1 hour");
    assert_eq!(
        driver.sent(),
        vec![grant(true, FolderLifetime::For { seconds: 3600 })]
    );
    driver.click("Allow reading only");
    driver.click("Always allow");
    assert_eq!(driver.sent(), vec![grant(false, FolderLifetime::Always)]);
    // The gateway refuses a helper a folder for good, so it is not offered.
    driver.snapshot(|snapshot| snapshot.threads[0].folder_requests[0].helper = true);
    assert!(!driver.shows("Always allow"));
    assert!(driver.shows("Allow in this conversation"));
}

#[gpui_kit::test]
fn proposed_settings_are_applied_only_after_a_second_click(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    let asking = sample.asking;
    sample.snapshot.threads.retain(|t| t.id == asking);
    let thread = &mut sample.snapshot.threads[0];
    thread.prompts.clear();
    thread.folder_requests.clear();
    let request = thread.app_requests[0].id;
    let mut driver = open(sample, Place::Inbox, cx);
    driver.click("Apply these values");
    assert_eq!(driver.sent(), vec![]);
    driver.click("Apply now");
    assert_eq!(
        driver.sent(),
        vec![Command::SettleAppRequest {
            thread: asking,
            request,
            settle: a206_core::app::Settle::Apply,
        }]
    );
    // One the gateway cannot apply offers only what the user can say.
    driver.snapshot(|snapshot| {
        snapshot.threads[0].app_requests[0].request.details = Some("By hand".to_owned());
    });
    assert!(!driver.shows("Apply these values"));
    assert!(driver.shows("Mark done"));
}

#[gpui_kit::test]
fn settings_are_saved_only_over_the_gateways_own(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), Place::Home, cx);
    let save = |driver: &mut Driver, scheme: &'static str| {
        driver.gateway.update(driver.cx, |gateway, cx| {
            gateway.save_settings(|settings| settings.theme_scheme = scheme.to_owned(), cx);
        });
    };
    driver
        .gateway
        .update(driver.cx, |gateway, _| gateway.loaded = false);
    save(&mut driver, "dark");
    assert_eq!(driver.sent(), vec![]);
    driver
        .gateway
        .update(driver.cx, |gateway, _| gateway.loaded = true);
    save(&mut driver, "dark");
    let sent = driver.sent();
    assert!(
        matches!(&sent[..], [Command::SaveSettings(settings)] if settings.theme_scheme == "dark"),
        "{sent:?}"
    );
}

/// A restart that waited for running work fails after the action returned;
/// only the reports that follow say so, from a gateway that still runs.
#[test]
fn a_restart_that_fails_later_is_told_once() {
    let mut gateway = Gateway::preloaded(a206_core::Snapshot::default(), Rc::new(|_| None));
    let why = Id::new_v4().to_string();
    let report = |failed: bool| {
        GatewayReport::new(
            String::new(),
            GatewayPhase::Running,
            None,
            failed.then(|| ErrorReport::new(ErrorKind::Unavailable, why.clone())),
        )
    };
    gateway.take_report(report(false));
    assert_eq!(gateway.failure, None);
    gateway.take_report(report(true));
    assert_eq!(gateway.link, Link::Connected);
    let told = gateway.failure.take().map(|told| told.report.to_string());
    assert!(told.is_some_and(|told| told.contains(&why)));
    // Dismissed, it stays dismissed while the reports repeat it.
    gateway.take_report(report(true));
    assert_eq!(gateway.failure, None);
}

#[gpui_kit::test]
fn outdated_gateway_banner_warns_and_can_be_dismissed(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), Place::Home, cx);
    let outdated_build = format!("0.1.0+old-{}", Id::new_v4().simple());
    let report_with = |pid: u32, build: &str| {
        let info = serde_json::json!({
            "version": "0.1.0",
            "protocol": 1,
            "build": build,
            "pid": pid,
            "uptime_seconds": 5,
            "data_dir": "/tmp",
            "active_runs": 0,
            "active_downloads": 0,
        });
        GatewayReport::new(
            "Local".to_owned(),
            GatewayPhase::Running,
            Some(serde_json::from_value(info).unwrap()),
            None,
        )
    };

    // Matching build shows no outdated banner.
    driver.gateway.update(driver.cx, |gw, cx| {
        gw.take_report(report_with(101, a206_core::BUILD_ID));
        cx.notify();
    });
    driver.draw();
    assert!(!driver.shows("Restart gateway"));

    // Outdated build shows the warning banner with Restart gateway + Dismiss.
    driver.gateway.update(driver.cx, |gw, cx| {
        gw.take_report(report_with(102, &outdated_build));
        cx.notify();
    });
    driver.draw();
    assert!(driver.shows("Restart gateway"));
    assert!(driver.shows("Dismiss"));

    // Dismiss hides the banner for this pid/build.
    driver.click("Dismiss");
    assert!(!driver.shows("Restart gateway"));

    // Matching build whose executable on disk was replaced (e.g. dirty rebuild)
    // still shows the restart banner even though BUILD_ID matches.
    let replaced_info = serde_json::json!({
        "version": "0.1.0",
        "protocol": 1,
        "build": a206_core::BUILD_ID,
        "pid": 101,
        "uptime_seconds": 8,
        "data_dir": "/tmp",
        "active_runs": 0,
        "active_downloads": 0,
        "executable_replaced": true,
    });
    driver.gateway.update(driver.cx, |gw, cx| {
        gw.take_report(GatewayReport::new(
            "Local".to_owned(),
            GatewayPhase::Running,
            Some(serde_json::from_value(replaced_info).unwrap()),
            None,
        ));
        cx.notify();
    });
    driver.draw();
    assert!(driver.shows("Restart gateway"));
    assert!(driver.shows("Dismiss"));
}

#[gpui_kit::test]
fn outdated_and_draining_banners_require_confirmation_before_interrupting_active_work(
    cx: &mut TestAppContext,
) {
    let mut driver = open(Sample::new(), Place::Home, cx);
    let outdated_build = format!("0.1.0+old-{}", Id::new_v4().simple());
    let report = |build: &str, active_runs: usize, accepting: Option<bool>, pending: bool| {
        let info = serde_json::json!({
            "version": "0.1.0",
            "protocol": 1,
            "build": build,
            "pid": 303,
            "uptime_seconds": 12,
            "data_dir": "/tmp",
            "active_runs": active_runs,
            "active_downloads": 0,
            "accepting_work": accepting,
        });
        GatewayReport::new(
            "Local".to_owned(),
            GatewayPhase::Running,
            Some(serde_json::from_value(info).unwrap()),
            None,
        )
        .with_pending_restart(pending)
    };

    // Outdated busy gateway offers Restart when idle + Restart now (requiring confirmation).
    driver.gateway.update(driver.cx, |gw, cx| {
        gw.take_report(report(&outdated_build, 2, Some(true), false));
        cx.notify();
    });
    driver.draw();
    assert!(driver.shows("Restart when idle"));
    assert!(driver.shows("Restart now"));
    assert!(!driver.shows("Confirm restart (interrupts work)"));

    driver.click("Restart now");
    assert!(driver.shows("Confirm restart (interrupts work)"));
    assert!(driver.shows("Keep waiting"));
    driver.click("Keep waiting");
    assert!(!driver.shows("Confirm restart (interrupts work)"));

    // Arming confirmation then transitioning through idle -> busy or into draining
    // must disarm confirmation so destructive restart never fires on one click.
    driver.click("Restart now");
    assert!(driver.shows("Confirm restart (interrupts work)"));
    driver.gateway.update(driver.cx, |gw, cx| {
        gw.take_report(report(&outdated_build, 0, Some(true), false));
        cx.notify();
    });
    driver.draw();
    driver.gateway.update(driver.cx, |gw, cx| {
        gw.take_report(report(&outdated_build, 1, Some(true), false));
        cx.notify();
    });
    driver.draw();
    assert!(!driver.shows("Confirm restart (interrupts work)"));

    // Arming confirmation on outdated busy, then transitioning to draining must disarm it.
    driver.click("Restart now");
    assert!(driver.shows("Confirm restart (interrupts work)"));

    // Reopened mid-drain (accepting_work=false, pending_restart=false) offers
    // Restart when idle, Restart now, and Resume accepting work (confirmation disarmed).
    driver.gateway.update(driver.cx, |gw, cx| {
        gw.take_report(report(a206_core::BUILD_ID, 1, Some(false), false));
        cx.notify();
    });
    driver.draw();
    assert!(driver.shows("Restart when idle"));
    assert!(driver.shows("Restart now"));
    assert!(driver.shows("Resume accepting work"));
    assert!(!driver.shows("Confirm restart (interrupts work)"));

    // Active pending_restart with active work offers Cancel restart and Restart now (with confirmation).
    driver.gateway.update(driver.cx, |gw, cx| {
        gw.take_report(report(a206_core::BUILD_ID, 1, Some(false), true));
        cx.notify();
    });
    driver.draw();
    assert!(driver.shows("Cancel restart"));
    assert!(driver.shows("Restart now"));
    assert!(!driver.shows("Restart when idle"));

    // Active pending_restart once idle (active_runs == 0) must NOT offer Restart now
    // because the drain watcher is already restarting the gateway.
    driver.gateway.update(driver.cx, |gw, cx| {
        gw.take_report(report(a206_core::BUILD_ID, 0, Some(false), true));
        cx.notify();
    });
    driver.draw();
    assert!(driver.shows("Cancel restart"));
    assert!(!driver.shows("Restart now"));
}

#[gpui_kit::test]
fn draining_confirmation_banner_wraps_within_minimum_720px_window(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let sample = Sample::new();
    let gateway = cx.new(|_| sample.gateway());
    let mut workspace = None;
    let window = {
        let gateway = gateway.clone();
        let workspace = &mut workspace;
        cx.open_window(size(px(720.), px(900.)), move |window, cx| {
            let view = cx.new(|cx| {
                let mut view = Workspace::new(gateway, window, cx);
                view.open(Place::Home, window, cx);
                view
            });
            *workspace = Some(view.clone());
            Root::new(view, window, cx)
        })
    };
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    let mut driver = Driver {
        cx,
        gateway,
        workspace: workspace.unwrap(),
    };
    let info = serde_json::json!({
        "version": "0.1.0",
        "protocol": 1,
        "build": a206_core::BUILD_ID,
        "pid": 606,
        "uptime_seconds": 12,
        "data_dir": "/tmp",
        "active_runs": 1,
        "active_downloads": 0,
        "accepting_work": false,
        "model_sources": true,
    });
    driver.gateway.update(driver.cx, |gw, cx| {
        gw.take_report(GatewayReport::new(
            "Local".to_owned(),
            GatewayPhase::Running,
            Some(serde_json::from_value(info).unwrap()),
            None,
        ));
        cx.notify();
    });
    driver.draw();
    driver.click("Restart now");

    for button in [
        "Restart when idle",
        "Confirm restart (interrupts work)",
        "Keep waiting",
        "Resume accepting work",
    ] {
        let bounds = driver
            .cx
            .debug_bounds(button)
            .unwrap_or_else(|| panic!("{button:?} must be visible in 720px window"));
        assert!(
            bounds.right() <= px(720.),
            "{button:?} overflowed minimum 720px window: right={:?}",
            bounds.right()
        );
    }
}

#[test]
fn an_answer_from_before_a_save_does_not_undo_it() {
    let mut gateway = Gateway::preloaded(a206_core::Snapshot::default(), Rc::new(|_| None));
    let with = |scheme: &str, threads: usize| {
        let mut snapshot = a206_core::Snapshot::default();
        snapshot.settings.theme_scheme = scheme.to_owned();
        snapshot.threads = (0..threads)
            .map(|_| a206_core::Thread::new(String::new(), a206_core::Mode::Chat))
            .collect();
        snapshot
    };
    let shown = |gateway: &Gateway| {
        (
            gateway.settings().theme_scheme.clone(),
            gateway.snapshot.threads.len(),
        )
    };
    assert!(gateway.take_snapshot(2, with("light", 2)));
    // An older answer arriving late changes nothing.
    assert!(!gateway.take_snapshot(1, with("dark", 1)));
    assert_eq!(shown(&gateway), ("light".to_owned(), 2));
    // Asked before the save finished: its conversations count, its settings
    // may be from before.
    gateway.settings_from = 4;
    assert!(gateway.take_snapshot(3, with("dark", 3)));
    assert_eq!(shown(&gateway), ("light".to_owned(), 3));
    assert!(gateway.take_snapshot(4, with("dark", 3)));
    assert_eq!(shown(&gateway), ("dark".to_owned(), 3));
}

/// WCAG relative luminance of an opaque color.
fn luminance(color: Hsla) -> f32 {
    let rgb = color.to_rgb();
    let channel = |v: f32| {
        if v <= 0.040_45 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(rgb.r) + 0.7152 * channel(rgb.g) + 0.0722 * channel(rgb.b)
}

fn contrast(a: Hsla, b: Hsla) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[gpui_kit::test]
fn text_is_readable_in_every_theme(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let mut failures = vec![];
    for design in Design::ALL.iter().copied() {
        for palette in Palette::ALL.iter().copied() {
            for scheme in [Scheme::Light, Scheme::Dark] {
                for level in [Contrast::Standard, Contrast::High] {
                    let theme = Theme::with_config(
                        design,
                        palette,
                        scheme,
                        level,
                        future_css_gpui::Direction::Ltr,
                    );
                    let (c, picked) = cx.update(|cx| {
                        crate::theme::apply(theme, None, cx);
                        let picked = gpui_kit::component::Theme::global(cx).list_active;
                        (Colors::of(cx), picked)
                    });
                    let mut pairs = vec![
                        ("text on canvas", c.text, c.canvas),
                        ("text on surface", c.text, c.surface),
                        ("text on card", c.text, c.card),
                        ("text on composer", c.text, c.composer),
                        ("text on own message", c.text, c.accent_subtle),
                        ("muted on canvas", c.muted, c.canvas),
                        ("muted on surface", c.muted, c.surface),
                        ("muted on card", c.muted, c.card),
                        ("muted on subtle", c.muted, c.subtle),
                        ("times on surface", c.subtle_text, c.surface),
                        ("rail", c.chrome_text, c.chrome),
                        ("rail headings", c.chrome_muted, c.chrome),
                        ("selected entry", c.nav_selected_text, c.nav_selected),
                        ("feature", c.feature_text, c.feature),
                        ("inbox count", c.on_warning, c.warning),
                        ("running count", c.on_info, c.info),
                        ("keywords", c.accent_text, c.canvas),
                        ("picked file", c.text, picked),
                    ];
                    for tone in Tone::ALL {
                        pairs.push(("status", tone.text(&c), tone.subtle(&c)));
                        pairs.push(("card text", c.text, tone.subtle(&c)));
                        pairs.push(("card label", c.muted, tone.subtle(&c)));
                        pairs.push(("code", tone.text(&c), c.canvas));
                        pairs.push(("kind of change", tone.text(&c), c.surface));
                    }
                    for (what, text, ground) in pairs {
                        assert!(text.a >= 1. && ground.a >= 1., "{what} is see-through");
                        let ratio = contrast(text, ground);
                        if ratio < 4.5 {
                            failures.push(format!(
                                "{design:?}/{palette:?}/{scheme:?}/{level:?}: {what} {ratio:.2}"
                            ));
                        }
                    }
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} pairs below 4.5:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn every_design_a_client_may_save_is_one_the_window_draws() {
    for design in a206_core::app::THEME_DESIGNS {
        assert!(Design::from_attribute(design).is_some(), "{design}");
    }
}

#[test]
fn window_options_enable_title_bar_drag_and_keep_title() {
    let bounds = gpui_kit::Bounds::new(gpui_kit::point(px(0.), px(0.)), size(px(1280.), px(820.)));
    let options = crate::window_options(bounds);
    assert!(options.app_owns_titlebar_drag);
    assert_eq!(options.app_id.as_deref(), Some("agent206"));
    let icon = options
        .icon
        .expect("main window must populate icon for X11 _NET_WM_ICON");
    assert_eq!(icon.dimensions(), (128, 128));
    let titlebar = options.titlebar.expect("window must have titlebar options");
    assert!(titlebar.appears_transparent);
    assert_eq!(titlebar.title.as_deref(), Some("Agent 206"));
}

#[gpui_kit::test]
fn quit_shortcut_binds_without_panicking(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::bind_quit(cx);
    });
}

#[gpui_kit::test]
fn main_window_draws_title_bar_with_window_controls(cx: &mut TestAppContext) {
    let driver = open(Sample::new(), Place::Home, cx);
    #[cfg(target_os = "linux")]
    {
        let window_handle = driver.cx.update(|window, _| window.window_handle());
        driver.cx.simulate_window_decorations_change(
            window_handle,
            gpui_kit::Decorations::Client {
                tiling: gpui_kit::Tiling::default(),
            },
        );
        driver.cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }
    driver.cx.update(|window, _| {
        assert!(
            gpui_kit::base::test_support::find(
                window,
                &[],
                &gpui_kit::ElementId::from("title-bar"),
            )
            .is_some(),
            "main window must render a title bar"
        );
        #[cfg(target_os = "linux")]
        for id in ["minimize", "maximize", "close"] {
            assert!(
                gpui_kit::base::test_support::find(window, &[], &gpui_kit::ElementId::from(id))
                    .is_some(),
                "main window must render the {id} control under CSD"
            );
        }
    });
}

#[gpui_kit::test]
fn sidebar_starts_open_across_pages_and_toggles_manually(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), Place::Home, cx);
    let rail_width = |driver: &mut Driver<'_>| {
        driver
            .cx
            .debug_bounds("sidebar")
            .expect("sidebar must be rendered")
            .size
            .width
    };
    assert!(rail_width(&mut driver) > px(150.), "starts expanded");
    for place in [
        Place::Chat(None),
        Place::Agents,
        Place::Memory(None),
        Place::Files(None),
        Place::Settings(Section::General),
    ] {
        driver.go(place);
        assert!(
            rail_width(&mut driver) > px(150.),
            "sidebar must stay expanded on {place:?}"
        );
    }
    driver.click("Toggle sidebar");
    assert!(rail_width(&mut driver) < px(80.), "collapses to icon rail");
    driver.go(Place::Home);
    driver.go(Place::Projects);
    assert!(
        rail_width(&mut driver) < px(80.),
        "stays collapsed across pages until toggled back"
    );
    driver.click("Toggle sidebar");
    assert!(rail_width(&mut driver) > px(150.), "expands back manually");
}

#[gpui_kit::test]
fn errors_in_problem_boxes_and_top_banner_are_copyable(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    let thread_id = sample.finished;
    let run_err = ErrorReport::new(
        ErrorKind::Provider,
        "the provider reported an error during the response (code: server_error)",
    );
    let thread = sample
        .snapshot
        .threads
        .iter_mut()
        .find(|t| t.id == thread_id)
        .unwrap();
    thread.state = a206_core::RunState::Failed;
    thread.error = Some(run_err);
    let mut driver = open(sample, Place::Chat(Some(thread_id)), cx);

    // Clicking Copy error on the inline ui::problem box copies the full error text.
    driver.click("Copy error");
    let copied = driver
        .cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .expect("clipboard should hold copied problem text");
    assert!(
        copied.contains("Run failed:") && copied.contains("server_error"),
        "unexpected copied problem text: {copied:?}"
    );

    // Top gateway failure banner also provides a one-click Copy button.
    driver.gateway.update(driver.cx, |gw, cx| {
        gw.failure = Some(crate::gateway::Failure {
            doing: "Saving the coding agent".to_owned(),
            report: ErrorReport::new(
                ErrorKind::NotFound,
                "backend executable is missing or inaccessible",
            ),
        });
        cx.notify();
    });
    driver.draw();
    driver.click("Copy");
    let banner_copied = driver
        .cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .expect("clipboard should hold copied banner text");
    assert!(
        banner_copied.contains("Saving the coding agent failed:")
            && banner_copied.contains("backend executable is missing or inaccessible"),
        "unexpected copied banner text: {banner_copied:?}"
    );
}
