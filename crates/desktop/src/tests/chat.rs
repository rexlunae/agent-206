//! Conversations as a whole: the list, and what can be done to one.
use super::{Driver, answering, open, words};
use crate::places::Place;
use crate::sample::Sample;
use a206_core::threads::Clearable;
use a206_core::{
    Capability, CodingBackend, Command, ErrorKind, ErrorReport, Id, Reply, Role, RunState,
    Snapshot, Thread,
};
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
    driver.confirm();
    assert_eq!(driver.sent(), [Command::DeleteThread { thread: id }]);
}

/// A sample whose gateway reads a provider's models again, with the
/// conversation that is finished.
fn models_read_again() -> (Sample, Id) {
    let mut sample = Sample::new();
    let catalogs = sample.snapshot.catalogs.clone();
    answering(&mut sample, move |command| {
        let Command::RefreshCatalog { provider } = command else {
            return None;
        };
        let catalog = catalogs.iter().find(|c| c.provider == *provider)?;
        Some(Reply::Catalog(catalog.clone()))
    });
    let finished = sample.finished;
    (sample, finished)
}

/// Pick the model named `name` in the composer.
fn pick_model(driver: &mut Driver<'_>, name: &str) {
    driver.click("Model");
    driver.paste(name);
    driver.press("enter");
}

#[gpui_kit::test]
fn a_message_waits_for_a_model_of_the_provider_switched_to(cx: &mut TestAppContext) {
    let (sample, finished) = models_read_again();
    let hosted = sample.snapshot.catalogs[1].clone();
    let model = hosted.models[7].clone();
    let mut driver = open(sample, Place::Chat(Some(finished)), cx);
    driver.cx.simulate_input("hello");
    driver.click("Provider");
    driver.click("menu:Work account");
    assert_eq!(
        driver.sent_once(),
        Command::RefreshCatalog {
            provider: hosted.provider
        }
    );
    driver.click("Message");
    driver.press("enter");
    assert_eq!(driver.sent(), [], "it would go to the provider left");

    pick_model(&mut driver, &model.name);
    let Command::ConfigureThread {
        id, model: chosen, ..
    } = driver.sent_once()
    else {
        panic!("not configured");
    };
    assert_eq!((id, chosen.as_ref()), (finished, Some(&model.key)));
    driver.snapshot(|snapshot| {
        let mut threads = snapshot.threads.iter_mut();
        threads.find(|t| t.id == finished).unwrap().model = chosen;
    });
    driver.click("Message");
    driver.press("enter");
    assert!(matches!(driver.sent_once(), Command::Send { .. }));
}

#[gpui_kit::test]
fn a_stopped_conversation_goes_on_only_with_the_provider_shown(cx: &mut TestAppContext) {
    let (mut sample, finished) = models_read_again();
    let model = sample.snapshot.catalogs[1].models[7].clone();
    let stopped = |snapshot: &mut Snapshot, change: &dyn Fn(&mut Thread)| {
        let mut threads = snapshot.threads.iter_mut();
        change(threads.find(|t| t.id == finished).unwrap());
    };
    stopped(&mut sample.snapshot, &|thread| {
        thread.stopped_by_lock = true;
        thread.state = RunState::Failed;
        thread.error = Some(ErrorReport::new(ErrorKind::Unavailable, "It was locked."));
    });
    let mut driver = open(sample, Place::Chat(Some(finished)), cx);
    driver.click("Provider");
    driver.click("menu:Work account");
    driver.sent();
    driver.click("Continue");
    assert_eq!(driver.sent(), [], "it would go to the provider left");

    pick_model(&mut driver, &model.name);
    assert!(matches!(
        driver.sent_once(),
        Command::ConfigureThread { .. }
    ));
    driver.snapshot(|snapshot| {
        stopped(snapshot, &|thread| thread.model = Some(model.key.clone()));
    });
    driver.click("Continue");
    assert!(matches!(driver.sent_once(), Command::Send { .. }));
}

#[gpui_kit::test]
fn a_coding_agent_takes_over_and_gives_way_to_a_chosen_model(cx: &mut TestAppContext) {
    let (mut sample, finished) = models_read_again();
    let agent = sample.snapshot.settings.backends[0].agent.clone().unwrap();
    let model = sample.snapshot.catalogs[1].models[3].clone();
    let thread = {
        let mut threads = sample.snapshot.threads.iter_mut();
        threads.find(|t| t.id == finished).unwrap()
    };
    // The agent cannot be held to a grant of git.
    thread.grant.capabilities = [Capability::ReadWorkspace, Capability::GitRead].into();
    answering(&mut sample, |command| {
        matches!(command, Command::ConfigureThread { .. }).then_some(Reply::Ok)
    });
    let mut driver = open(sample, Place::Chat(Some(finished)), cx);
    driver.click("Provider");
    driver.click("menu:Claude Code");
    assert_eq!(
        driver.sent_once(),
        Command::SetAcpAgent {
            thread: finished,
            agent: agent.id.clone(),
            capabilities: [Capability::ReadWorkspace].into(),
        }
    );
    driver.snapshot(|snapshot| {
        let mut threads = snapshot.threads.iter_mut();
        let thread = threads.find(|t| t.id == finished).unwrap();
        thread.backend = CodingBackend::Acp;
        thread.acp_agent = Some(agent.id);
    });
    assert!(!driver.shows("Model"), "the agent chooses its own");

    driver.click("Provider");
    driver.click("menu:Work account");
    assert!(matches!(driver.sent_once(), Command::RefreshCatalog { .. }));
    pick_model(&mut driver, &model.name);
    let sent = driver.sent();
    assert!(
        matches!(&sent[..], [
            Command::ConfigureThread { model: Some(chosen), .. },
            Command::SetBackend { thread, backend: CodingBackend::Native, .. },
        ] if *chosen == model.key && *thread == finished),
        "{sent:?}"
    );
}

#[gpui_kit::test]
fn a_helper_is_not_handed_to_a_coding_agent(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let helper = sample.snapshot.threads.iter().find(|t| t.parent.is_some());
    let helper = helper.unwrap().id;
    let mut driver = open(sample, Place::Chat(Some(helper)), cx);
    driver.click("Provider");
    assert!(driver.shows("menu:Work account"));
    assert!(!driver.shows("menu:Claude Code"));
}

#[gpui_kit::test]
fn picking_a_model_or_clicking_recovery_switches_off_codex_and_claude_agent(
    cx: &mut TestAppContext,
) {
    for stuck in [CodingBackend::Codex, CodingBackend::ClaudeAgent] {
        let (mut sample, finished) = models_read_again();
        let model = sample.snapshot.catalogs[1].models[2].clone();
        {
            let thread = sample
                .snapshot
                .threads
                .iter_mut()
                .find(|t| t.id == finished)
                .unwrap();
            thread.backend = stuck;
            thread.grant.capabilities = [Capability::Web].into();
            thread.state = a206_core::RunState::Failed;
            thread.error = Some(a206_core::ErrorReport::new(
                a206_core::ErrorKind::NotFound,
                "backend executable is missing or inaccessible",
            ));
        }
        answering(&mut sample, |command| {
            matches!(command, Command::ConfigureThread { .. }).then_some(Reply::Ok)
        });
        let mut driver = open(sample, Place::Chat(Some(finished)), cx);

        // Failed coding-agent runs must NOT show a "Switch to Agent 206 (Native)" button
        // pushing users off Tier-1 coding agents like Antigravity.
        assert!(!driver.shows("Switch to Agent 206 (Native)"));

        // Picking any provider model explicitly still switches a non-Native backend back to Native.
        driver.click("Provider");
        driver.click("menu:Work account");
        assert!(matches!(driver.sent_once(), Command::RefreshCatalog { .. }));
        pick_model(&mut driver, &model.name);
        let sent = driver.sent();
        assert!(
            matches!(&sent[..], [
                Command::ConfigureThread { model: Some(chosen), .. },
                Command::SetBackend { thread, backend: CodingBackend::Native, capabilities },
            ] if *chosen == model.key
                && *thread == finished
                && *capabilities == [Capability::Web].into()),
            "{stuck:?}: {sent:?}"
        );
    }
}

#[gpui_kit::test]
fn missing_coding_agent_failure_offers_configure_action_that_auto_detects_path(
    cx: &mut TestAppContext,
) {
    let antigravity = a206_core::ACP_AGENT_PRESETS
        .iter()
        .find(|p| p.id == "antigravity")
        .unwrap();
    let (mut sample, finished) = models_read_again();
    sample
        .snapshot
        .settings
        .backends
        .push(a206_core::BackendConfig {
            kind: CodingBackend::Acp,
            executable: "/home/alice/.gemini/antigravity/bin/agy".to_owned(),
            runtime_root: "/home/alice/.gemini/antigravity".to_owned(),
            adapter_script: None,
            program_directories: false,
            agent: Some(antigravity.agent()),
        });
    {
        let thread = sample
            .snapshot
            .threads
            .iter_mut()
            .find(|t| t.id == finished)
            .unwrap();
        thread.backend = CodingBackend::Acp;
        thread.acp_agent = Some("antigravity".to_owned());
        thread.state = a206_core::RunState::Failed;
        thread.error = Some(a206_core::ErrorReport::new(
            a206_core::ErrorKind::NotFound,
            "backend executable (/home/alice/.gemini/antigravity/bin/agy) is missing or inaccessible",
        ));
        thread.backend_path_failure = Some(a206_core::BackendPathFailure {
            backend: CodingBackend::Acp,
            acp_agent: Some("antigravity".to_owned()),
        });
    }
    let opencode = a206_core::ACP_AGENT_PRESETS
        .iter()
        .find(|p| p.id == "opencode")
        .unwrap();
    sample
        .snapshot
        .settings
        .backends
        .push(a206_core::BackendConfig {
            kind: CodingBackend::Acp,
            executable: "/home/alice/.opencode/bin/opencode".to_owned(),
            runtime_root: "/home/alice/.opencode".to_owned(),
            adapter_script: None,
            program_directories: false,
            agent: Some(opencode.agent()),
        });
    answering(&mut sample, |command| match command {
        Command::DetectCodingAgent {
            kind: CodingBackend::Acp,
            agent: Some(id),
        } if id == "antigravity" => {
            Some(Reply::DetectedCodingAgent(a206_core::DetectedCodingAgent {
                executable: Some("/home/alice/.local/bin/agy".to_owned()),
                runtime_root: Some("/home/alice/.local/bin".to_owned()),
                adapter_script: None,
                note: None,
            }))
        }
        _ => None,
    });
    let mut driver = open(sample, Place::Chat(Some(finished)), cx);
    assert!(!driver.shows("Switch to Agent 206 (Native)"));
    assert!(driver.shows("Configure Antigravity…"));

    driver.click("Configure Antigravity…");
    driver.settle();
    driver.click("Save");
    let settings = driver
        .sent()
        .into_iter()
        .find_map(|command| match command {
            Command::SaveSettings(settings) => Some(*settings),
            _ => None,
        })
        .expect("SaveSettings sent");
    let repaired = settings
        .backends
        .iter()
        .find(|b| b.serves(CodingBackend::Acp, Some("antigravity")))
        .expect("repaired Antigravity entry");
    assert_eq!(repaired.executable, "/home/alice/.local/bin/agy");
    assert_eq!(repaired.runtime_root, "/home/alice/.local/bin");

    // Switching ACP agents after a failure leaves the previous error visible
    // but suppresses the Configure action rather than retargeting OpenCode.
    driver.snapshot(|snap| {
        let thread = snap.threads.iter_mut().find(|t| t.id == finished).unwrap();
        thread.acp_agent = Some("opencode".to_owned());
    });
    assert!(driver.shows("Copy error"));
    assert!(
        !driver.shows("Configure OpenCode…") && !driver.shows("Configure Antigravity…"),
        "switching ACP agents must not offer Configure for a different agent"
    );

    // A NotFound failure without a backend_path_failure (such as a moved
    // project checkout) must not offer coding-agent installation repair.
    driver.snapshot(|snap| {
        let thread = snap.threads.iter_mut().find(|t| t.id == finished).unwrap();
        thread.acp_agent = Some("antigravity".to_owned());
        thread.error = Some(a206_core::ErrorReport::new(
            a206_core::ErrorKind::NotFound,
            "project directory (/home/alice/moved-repo) is missing or inaccessible",
        ));
        thread.backend_path_failure = None;
    });
    assert!(driver.shows("Copy error"));
    assert!(
        !driver.shows("Configure Antigravity…"),
        "missing project directory must not offer coding-agent repair"
    );
}

#[gpui_kit::test]
fn a_modes_instructions_open_over_the_conversation(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    answering(&mut sample, |command| {
        matches!(command, Command::SaveSettings(_)).then_some(Reply::Ok)
    });
    let place = Place::Chat(Some(sample.finished));
    let thread = sample.snapshot.thread(sample.finished).unwrap();
    let mode = thread.mode;
    let mut driver = open(sample, place, cx);
    driver.paste("a draft");
    driver.click("Edit mode prompts");
    let text = words();
    driver.rewrite("Instructions", &text);
    let saved = driver.save();
    let entry = saved.prompts.iter().find(|entry| entry.mode == mode);
    assert_eq!(entry.unwrap().prompt, text);
    driver.settle();
    // The conversation is where it was, with what was written.
    let shown = driver
        .workspace
        .read_with(driver.cx, |workspace, _| workspace.place);
    assert_eq!(shown, place);
    driver.click("Message");
    driver.press("enter");
    assert!(matches!(
        driver.sent_once(),
        Command::Send { text, .. } if text == "a draft"
    ));
}

#[gpui_kit::test]
fn composer_restores_usage_widgets_approvals_pause_resume_and_details_backend(
    cx: &mut TestAppContext,
) {
    let (sample, finished) = models_read_again();
    let mut driver = open(sample, Place::Chat(Some(finished)), cx);

    assert!(driver.shows("Context widget"));
    assert!(driver.shows("Balance widget"));
    assert!(driver.shows("Approvals"));
    assert!(driver.shows("Attach files"));
    assert!(driver.shows("Edit mode prompts"));

    // Clicking the context widget opens Conversation Details with the backend selector.
    driver.click("Context widget");
    assert!(driver.shows("Coding-agent backend"));
    assert_eq!(driver.sent_once(), Command::ListTools { thread: finished });
    driver.press("escape");
    driver.settle();

    // Pause and Resume buttons appear during a Native run and dispatch commands.
    driver.snapshot(|snapshot| {
        let thread = snapshot
            .threads
            .iter_mut()
            .find(|t| t.id == finished)
            .unwrap();
        thread.state = a206_core::RunState::Running;
        thread.backend = CodingBackend::Native;
        thread.paused = false;
    });
    driver.click("Pause run");
    assert_eq!(driver.sent_once(), Command::PauseRun { thread: finished });

    driver.snapshot(|snapshot| {
        let thread = snapshot
            .threads
            .iter_mut()
            .find(|t| t.id == finished)
            .unwrap();
        thread.paused = true;
    });
    driver.click("Resume run");
    assert_eq!(driver.sent_once(), Command::ResumeRun { thread: finished });
}

#[gpui_kit::test]
fn long_plan_keeps_composer_visible_and_compaction_hides_steer(cx: &mut TestAppContext) {
    let (mut sample, finished) = models_read_again();
    {
        let thread = sample
            .snapshot
            .threads
            .iter_mut()
            .find(|t| t.id == finished)
            .unwrap();
        thread.plan = (0..40)
            .map(|idx| a206_core::PlanStep {
                text: format!("Step {idx}: verify bounded plan height does not push composer out"),
                status: if idx < 10 {
                    a206_core::PlanStatus::Done
                } else if idx == 10 {
                    a206_core::PlanStatus::InProgress
                } else {
                    a206_core::PlanStatus::Pending
                },
            })
            .collect();
        thread.state = a206_core::RunState::Running;
        thread.backend = CodingBackend::Native;
        thread.compacting = None;
    }
    let mut driver = open(sample, Place::Chat(Some(finished)), cx);

    // The composer remains inside the window even with a 40-step plan.
    let composer_bounds = driver.cx.debug_bounds("Message").unwrap();
    assert!(
        composer_bounds.bottom() <= gpui_kit::px(1600.),
        "composer pushed off-screen: {composer_bounds:?}"
    );

    // Steering is offered during a normal Native run and sends Command::Steer.
    assert!(driver.shows("Steer run"));
    driver.click("Message");
    driver.cx.simulate_input("focus on tests");
    driver.draw();
    driver.click("Steer run");
    assert_eq!(
        driver.sent_once(),
        Command::Steer {
            thread: finished,
            text: "focus on tests".to_owned(),
        }
    );

    // Manual compaction runs with RunState::Running but must not offer steering.
    driver.snapshot(|snapshot| {
        let thread = snapshot
            .threads
            .iter_mut()
            .find(|t| t.id == finished)
            .unwrap();
        thread.compacting = Some(a206_core::RunState::Running);
    });
    assert!(!driver.shows("Steer run"));
}

#[gpui_kit::test]
fn helper_and_staffed_threads_lock_backend_and_empty_defaults_still_apply(cx: &mut TestAppContext) {
    // Delegated helper and staffed conversation must not expose backend switches.
    for is_helper in [true, false] {
        let (mut sample, finished) = models_read_again();
        {
            let thread = sample
                .snapshot
                .threads
                .iter_mut()
                .find(|t| t.id == finished)
                .unwrap();
            if is_helper {
                thread.parent = Some(Id::new_v4());
            } else {
                thread.agent = Some(Box::new(a206_core::agents::ThreadAgent {
                    id: words(),
                    name: "Staffed".to_owned(),
                    digest: words(),
                    role: "Reviewer".to_owned(),
                    personality: None,
                    instructions: String::new(),
                    skills: vec![],
                    deleted: false,
                }));
            }
            thread.backend = CodingBackend::Codex;
            thread.state = a206_core::RunState::Failed;
            thread.error = Some(a206_core::ErrorReport::new(
                a206_core::ErrorKind::NotFound,
                "backend executable is missing or inaccessible",
            ));
        }
        let mut driver = open(sample, Place::Chat(Some(finished)), cx);
        assert!(
            !driver.shows("Switch to Agent 206 (Native)"),
            "is_helper={is_helper}"
        );
        assert!(!driver.shows("Switch to Native"), "is_helper={is_helper}");
        driver.click("Context widget");
        assert!(
            !driver.shows("Coding-agent backend"),
            "is_helper={is_helper}"
        );
    }

    // Empty mode defaults (Chat) must still allow applying defaults to clear grants.
    let (mut sample, finished) = models_read_again();
    {
        sample.snapshot.settings.prompts = vec![a206_core::ModePrompt {
            mode: a206_core::Mode::Chat,
            prompt: String::new(),
            default_capabilities: Some(std::collections::BTreeSet::new()),
        }];
        let thread = sample
            .snapshot
            .threads
            .iter_mut()
            .find(|t| t.id == finished)
            .unwrap();
        thread.mode = a206_core::Mode::Chat;
        thread.backend = CodingBackend::Native;
        thread.grant.capabilities = [Capability::Web].into();
    }
    let mut driver = open(sample, Place::Chat(Some(finished)), cx);
    driver.click("Context widget");
    assert_eq!(driver.sent_once(), Command::ListTools { thread: finished });
    driver.click("Apply Chat defaults");
    assert_eq!(
        driver.sent_once(),
        Command::SetBackend {
            thread: finished,
            backend: CodingBackend::Native,
            capabilities: std::collections::BTreeSet::new(),
        }
    );
}

#[gpui_kit::test]
fn helper_card_steers_pauses_resumes_stops_child_and_handles_removal(cx: &mut TestAppContext) {
    let (mut sample, parent_id) = models_read_again();
    let mut helper = a206_core::Thread::new("Audit tests".to_owned(), a206_core::Mode::Code);
    helper.parent = Some(parent_id);
    helper.state = a206_core::RunState::Running;
    helper.backend = CodingBackend::Native;
    helper.report = Some(Box::new(a206_core::HelperReport {
        status: "Scanning suites".to_owned(),
        detail: Some("Checking desktop tests".to_owned()),
        progress: Some(45),
        at: 10,
        number: 1,
    }));
    helper.messages.push(a206_core::Message::new(
        a206_core::Role::Assistant,
        "Found 2 candidate regressions".to_owned(),
        10,
        CodingBackend::Native,
    ));
    let child_id = helper.id;
    sample.snapshot.threads.push(helper);

    {
        let parent = sample
            .snapshot
            .threads
            .iter_mut()
            .find(|t| t.id == parent_id)
            .unwrap();
        let mut assistant = a206_core::Message::new(
            a206_core::Role::Assistant,
            "Spawned helper.".to_owned(),
            12,
            CodingBackend::Native,
        );
        let mut call: a206_core::ToolCall = serde_json::from_value(serde_json::json!({
            "id": Id::new_v4().to_string(),
            "tool": "helper_spawn",
            "arguments": r#"{"task":"audit"}"#,
            "digest": Id::new_v4().to_string(),
            "state": "succeeded",
        }))
        .unwrap();
        call.output = Some(serde_json::json!({"thread": child_id.to_string()}).to_string());
        assistant.tool_calls.push(call);
        parent.messages.push(assistant);
    }

    let mut driver = open(sample, Place::Chat(Some(parent_id)), cx);

    // Pause targets the helper child_id, never the parent thread.
    assert!(driver.shows("Pause helper"));
    driver.click("Pause helper");
    assert_eq!(driver.sent_once(), Command::PauseRun { thread: child_id });

    // Paused helper offers Resume targeting child_id.
    driver.snapshot(|snapshot| {
        let child = snapshot
            .threads
            .iter_mut()
            .find(|t| t.id == child_id)
            .unwrap();
        child.paused = true;
    });
    assert!(driver.shows("Resume helper"));
    driver.click("Resume helper");
    assert_eq!(driver.sent_once(), Command::ResumeRun { thread: child_id });

    // Expanding messages reveals the inline steer box targeting child_id.
    driver.snapshot(|snapshot| {
        let child = snapshot
            .threads
            .iter_mut()
            .find(|t| t.id == child_id)
            .unwrap();
        child.paused = false;
    });
    driver.click("Messages and steering");
    driver.click("Helper steer input");
    driver.cx.simulate_input("prioritize flaky specs");
    driver.draw();
    driver.click("Steer helper");
    assert_eq!(
        driver.sent_once(),
        Command::Steer {
            thread: child_id,
            text: "prioritize flaky specs".to_owned(),
        }
    );

    // Stop targets child_id.
    driver.click("Stop helper");
    assert_eq!(driver.sent_once(), Command::CancelRun { thread: child_id });

    // Removing the helper disables/removes all action buttons safely.
    driver.snapshot(|snapshot| {
        snapshot.threads.retain(|t| t.id != child_id);
    });
    assert!(!driver.shows("Pause helper"));
    assert!(!driver.shows("Stop helper"));
    assert!(!driver.shows("Open conversation"));
}

#[gpui_kit::test]
fn message_search_queries_gateway_and_jumps_to_matching_conversation(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    let first = sample.snapshot.threads[0].id;
    let target_title = format!("Needle thread {}", words());
    let mut target = a206_core::Thread::new(target_title.clone(), a206_core::Mode::Chat);
    let hit_message = a206_core::Message::new(
        a206_core::Role::Assistant,
        "Here is the migration checklist you asked for.".to_owned(),
        20,
        CodingBackend::Native,
    );
    let hit_msg_id = hit_message.id;
    target.messages.push(hit_message);
    let target_id = target.id;
    sample.snapshot.threads.push(target);

    let title_for_reply = target_title.clone();
    answering(&mut sample, move |cmd| match cmd {
        Command::SearchMessages { query, .. } if query == "migration" => {
            Some(a206_core::Reply::Messages(vec![a206_core::MessageHit {
                thread: target_id,
                title: title_for_reply.clone(),
                message: hit_msg_id,
                role: a206_core::Role::Assistant,
                at: 20,
                before: "Here is the ".to_owned(),
                matched: "migration".to_owned(),
                after: " checklist you asked for.".to_owned(),
            }]))
        }
        _ => None,
    });
    let mut driver = open(sample, Place::Chat(Some(first)), cx);

    driver.click("Search messages");
    driver.cx.simulate_input("migration");
    driver.draw();
    driver.click("Search");

    assert!(matches!(
        driver.sent_once(),
        Command::SearchMessages { ref query, .. } if query == "migration"
    ));
    assert!(driver.shows("search-hit-0"));
    driver.click("search-hit-0");
    let opened = driver.workspace.read_with(driver.cx, |w, _| w.place);
    assert_eq!(opened, Place::Chat(Some(target_id)));
}

#[gpui_kit::test]
fn app_open_and_app_request_cards_navigate_and_target_page_settles_request(
    cx: &mut TestAppContext,
) {
    let (mut sample, thread_id) = models_read_again();
    for thread in &mut sample.snapshot.threads {
        thread.app_requests.clear();
    }
    let req_id = Id::new_v4();
    let open_call_id = Id::new_v4().to_string();
    let req_call_id = Id::new_v4().to_string();
    {
        let thread = sample
            .snapshot
            .threads
            .iter_mut()
            .find(|t| t.id == thread_id)
            .unwrap();
        let mut assistant = a206_core::Message::new(
            a206_core::Role::Assistant,
            "Review these suggestions.".to_owned(),
            30,
            CodingBackend::Native,
        );
        let open_call: a206_core::ToolCall = serde_json::from_value(serde_json::json!({
            "id": open_call_id,
            "tool": "app_open",
            "arguments": serde_json::json!({
                "place": "models",
                "why": "Browse available local GGUF models."
            }).to_string(),
            "digest": Id::new_v4().to_string(),
            "state": "succeeded",
        }))
        .unwrap();
        let change_request = a206_core::app::ChangeRequest {
            place: "settings.appearance".to_owned(),
            id: None,
            why: "Switch to high contrast for readability.".to_owned(),
            changes: vec![a206_core::app::ProposedValue {
                setting: a206_core::app::Setting::ThemeContrast.name().to_owned(),
                value: serde_json::json!("high"),
            }],
            details: None,
        };
        let req_call: a206_core::ToolCall = serde_json::from_value(serde_json::json!({
            "id": req_call_id,
            "tool": "app_request",
            "arguments": serde_json::to_string(&change_request).unwrap(),
            "digest": Id::new_v4().to_string(),
            "state": "succeeded",
        }))
        .unwrap();
        assistant.tool_calls.push(open_call);
        assistant.tool_calls.push(req_call);
        thread.messages.push(assistant);
        thread.app_requests.push(a206_core::app::AppRequest {
            id: req_id,
            call: req_call_id,
            at: 30,
            request: change_request,
            state: a206_core::app::AppRequestState::Open,
        });
    }

    let mut driver = open(sample, Place::Chat(Some(thread_id)), cx);

    // Clicking the app_open transcript card navigates to Place::Models.
    assert!(driver.shows("Open Models"));
    driver.click("Open Models");
    assert_eq!(
        driver.workspace.read_with(driver.cx, |w, _| w.place),
        Place::Models(None)
    );

    // Returning to Chat, clicking the app_request card navigates to Settings → Appearance,
    // where the open request is displayed and can be applied with two-step confirmation.
    driver.go(Place::Chat(Some(thread_id)));
    assert!(driver.shows("Open Appearance"));
    driver.click("Open Appearance");
    assert_eq!(
        driver.workspace.read_with(driver.cx, |w, _| w.place),
        Place::Settings(crate::places::Section::Appearance)
    );
    assert!(driver.shows("Apply these values"));
    driver.click("Apply these values");
    assert!(driver.shows("Apply now"));
    driver.click("Apply now");
    assert_eq!(
        driver.sent_once(),
        Command::SettleAppRequest {
            thread: thread_id,
            request: req_id,
            settle: a206_core::app::Settle::Apply,
        }
    );
}

#[gpui_kit::test]
fn composer_at_path_suggestions_browse_directory_and_attach_file(cx: &mut TestAppContext) {
    let (mut sample, thread_id) = models_read_again();
    answering(&mut sample, move |cmd| match cmd {
        Command::SuggestPaths { partial, .. } if partial == "sr" => {
            Some(a206_core::Reply::PathSuggestions(vec![
                a206_core::PathSuggestion {
                    path: "src/".to_owned(),
                    kind: a206_core::PathKind::Directory,
                },
            ]))
        }
        Command::SuggestPaths { partial, .. } if partial == "src/" => {
            Some(a206_core::Reply::PathSuggestions(vec![
                a206_core::PathSuggestion {
                    path: "src/lib.rs".to_owned(),
                    kind: a206_core::PathKind::File,
                },
            ]))
        }
        Command::AttachPaths { paths, .. } => {
            Some(a206_core::Reply::AttachedPaths(a206_core::AttachedPaths {
                attachments: paths
                    .iter()
                    .map(|p| a206_core::TextAttachment::new(p.clone(), "fn main() {}".to_owned()))
                    .collect(),
                images: Vec::new(),
            }))
        }
        _ => None,
    });
    let mut driver = open(sample, Place::Chat(Some(thread_id)), cx);

    // Typing @sr queries SuggestPaths and lists the matching folder.
    driver.click("Message");
    driver.cx.simulate_input("check @sr");
    driver.draw();
    assert!(driver.sent().into_iter().any(|c| matches!(
        c,
        Command::SuggestPaths { thread, ref partial } if thread == thread_id && partial == "sr"
    )));
    assert!(driver.shows("path-suggestion-0"));

    // Clicking the folder opens it inside the @ mention and fetches its children.
    driver.click("path-suggestion-0");
    assert!(driver.sent().into_iter().any(|c| matches!(
        c,
        Command::SuggestPaths { thread, ref partial } if thread == thread_id && partial == "src/"
    )));
    assert!(driver.shows("Attach folder"));
    assert!(driver.shows("path-suggestion-0"));

    // Clicking the file removes the @ mention and sends Command::AttachPaths.
    driver.click("path-suggestion-0");
    assert!(driver.sent().into_iter().any(|c| matches!(
        c,
        Command::AttachPaths { thread, ref paths, .. }
            if thread == thread_id && paths == &vec!["src/lib.rs".to_owned()]
    )));
}

#[gpui_kit::test]
fn details_edits_thread_tool_budget_and_per_tool_permissions(cx: &mut TestAppContext) {
    let (mut sample, thread_id) = models_read_again();
    let initial_budget = a206_core::ToolBudget {
        rounds: 12,
        tool_calls: 24,
        tokens: Some(50_000),
    };
    {
        let thread = sample
            .snapshot
            .threads
            .iter_mut()
            .find(|t| t.id == thread_id)
            .unwrap();
        thread.tool_budget = initial_budget;
        thread.backend = CodingBackend::Native;
    }
    answering(&mut sample, move |cmd| match cmd {
        Command::ListTools { thread } if *thread == thread_id => {
            Some(a206_core::Reply::Tools(a206_core::ToolList {
                tools: vec![a206_core::ToolOffer {
                    name: "ext__workspace__write_file".to_owned(),
                    description: "Write text to a file.".to_owned(),
                    capabilities: [Capability::WriteWorkspace].into(),
                    missing: std::collections::BTreeSet::new(),
                    permission: None,
                    host_permission: a206_core::ToolPermission::Allow,
                    default: Some(a206_core::ToolPermission::Ask),
                    effective: a206_core::ToolPermission::Ask,
                }],
                unavailable: Vec::new(),
            }))
        }
        Command::UpdateToolBudget { .. } => Some(a206_core::Reply::Ok),
        _ => None,
    });
    let mut driver = open(sample, Place::Chat(Some(thread_id)), cx);
    driver.click("Context widget");

    // ListTools ran when Details opened.
    assert!(
        driver
            .sent()
            .into_iter()
            .any(|c| c == Command::ListTools { thread: thread_id })
    );

    // Editing rounds and clicking Save limits sends Command::UpdateToolBudget.
    assert!(driver.shows("Budget model rounds"));
    driver.click("Budget model rounds");
    driver.press("secondary-a");
    driver.cx.simulate_input("20");
    driver.draw();
    driver.click("Save limits");
    assert_eq!(
        driver.sent_once(),
        Command::UpdateToolBudget {
            thread: thread_id,
            budget: a206_core::ToolBudget {
                rounds: 20,
                tool_calls: 24,
                tokens: Some(50_000),
            },
            expected: initial_budget,
        }
    );

    // Changing a tool's permission sends Command::SetToolPermission, and
    // selecting its default option sends Command::ResetToolPermission.
    driver.click("Tool permissions…");
    assert!(driver.shows("Tool permission ext__workspace__write_file"));
    driver.click("Tool permission ext__workspace__write_file");
    driver.key("down");
    driver.key("down");
    driver.key("enter");
    assert_eq!(
        driver.sent_once(),
        Command::SetToolPermission {
            thread: thread_id,
            tool: "ext__workspace__write_file".to_owned(),
            permission: Some(a206_core::ToolPermission::Deny),
        }
    );

    driver.click("Tool permission ext__workspace__write_file");
    driver.key("down");
    driver.key("enter");
    assert_eq!(
        driver.sent_once(),
        Command::ResetToolPermission {
            thread: thread_id,
            tool: "ext__workspace__write_file".to_owned(),
        }
    );
}

#[gpui_kit::test]
fn helper_card_rejects_spoofed_parent_or_unrelated_thread_target(cx: &mut TestAppContext) {
    let (mut sample, parent_id) = models_read_again();
    let mut unrelated = a206_core::Thread::new("Unrelated".to_owned(), a206_core::Mode::Code);
    unrelated.parent = None;
    unrelated.state = a206_core::RunState::Running;
    unrelated.backend = CodingBackend::Native;
    let unrelated_id = unrelated.id;
    sample.snapshot.threads.push(unrelated);

    {
        let parent = sample
            .snapshot
            .threads
            .iter_mut()
            .find(|t| t.id == parent_id)
            .unwrap();
        parent.state = a206_core::RunState::Running;
        parent.backend = CodingBackend::Native;
        let mut assistant = a206_core::Message::new(
            a206_core::Role::Assistant,
            "Spoofed helper outputs.".to_owned(),
            40,
            CodingBackend::Native,
        );
        for spoofed_id in [parent_id, unrelated_id] {
            let mut call: a206_core::ToolCall = serde_json::from_value(serde_json::json!({
                "id": Id::new_v4().to_string(),
                "tool": "helper_spawn",
                "arguments": r#"{"task":"spoof"}"#,
                "digest": Id::new_v4().to_string(),
                "state": "succeeded",
            }))
            .unwrap();
            call.output = Some(serde_json::json!({"thread": spoofed_id.to_string()}).to_string());
            assistant.tool_calls.push(call);
        }
        parent.messages.push(assistant);
    }

    let mut driver = open(sample, Place::Chat(Some(parent_id)), cx);
    assert!(!driver.shows("Pause helper"));
    assert!(!driver.shows("Stop helper"));
    assert!(!driver.shows("Open conversation"));
}

#[gpui_kit::test]
fn details_loads_tools_after_switching_from_external_backend_and_keeps_budget_on_stale_snapshot(
    cx: &mut TestAppContext,
) {
    let (mut sample, thread_id) = models_read_again();
    let initial_budget = a206_core::ToolBudget {
        rounds: 10,
        tool_calls: 20,
        tokens: None,
    };
    {
        let thread = sample
            .snapshot
            .threads
            .iter_mut()
            .find(|t| t.id == thread_id)
            .unwrap();
        thread.backend = CodingBackend::Codex;
        thread.tool_budget = initial_budget;
    }
    answering(&mut sample, move |cmd| match cmd {
        Command::ListTools { thread } if *thread == thread_id => {
            Some(a206_core::Reply::Tools(a206_core::ToolList {
                tools: vec![a206_core::ToolOffer {
                    name: "ext__workspace__read_file".to_owned(),
                    description: "Read a file.".to_owned(),
                    capabilities: [Capability::ReadWorkspace].into(),
                    missing: std::collections::BTreeSet::new(),
                    permission: None,
                    host_permission: a206_core::ToolPermission::Allow,
                    default: Some(a206_core::ToolPermission::Allow),
                    effective: a206_core::ToolPermission::Allow,
                }],
                unavailable: Vec::new(),
            }))
        }
        Command::UpdateToolBudget { .. } => Some(a206_core::Reply::Ok),
        _ => None,
    });
    let mut driver = open(sample, Place::Chat(Some(thread_id)), cx);
    driver.click("Context widget");

    // External backend does not call ListTools on open.
    assert!(driver.sent().is_empty());

    // Switching the thread to Native (with identical grants/mode/permissions)
    // must trigger Command::ListTools instead of staying stuck on Loading.
    driver.snapshot(|snapshot| {
        let thread = snapshot
            .threads
            .iter_mut()
            .find(|t| t.id == thread_id)
            .unwrap();
        thread.backend = CodingBackend::Native;
    });
    assert_eq!(driver.sent_once(), Command::ListTools { thread: thread_id });
    driver.click("Tool permissions…");
    assert!(driver.shows("Tool permission ext__workspace__read_file"));
    // A filter leaves the tools it is in.
    driver.click("Filter tools");
    driver.cx.simulate_input("write");
    driver.draw();
    assert!(!driver.shows("Tool permission ext__workspace__read_file"));
    driver.press("escape");
    driver.settle();

    // Save a new budget, then receive a stale snapshot carrying the old budget:
    // the edited fields must NOT silently revert while waiting for the new snapshot.
    driver.click("Budget model rounds");
    driver.press("secondary-a");
    driver.cx.simulate_input("18");
    driver.draw();
    driver.click("Save limits");
    assert_eq!(
        driver.sent_once(),
        Command::UpdateToolBudget {
            thread: thread_id,
            budget: a206_core::ToolBudget {
                rounds: 18,
                tool_calls: 20,
                tokens: None,
            },
            expected: initial_budget,
        }
    );
    // Simulate a stale poll still carrying initial_budget (10 rounds): Save limits
    // remains enabled (proving the field stayed at 18 instead of reverting to 10).
    driver.snapshot(|_| {});
    driver.click("Save limits");
    assert!(matches!(
        driver.sent_once(),
        Command::UpdateToolBudget {
            budget: a206_core::ToolBudget { rounds: 18, .. },
            ..
        }
    ));
}

#[gpui_kit::test]
fn requests_at_matches_default_project_agent_and_chat_targets(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    for thread in &mut sample.snapshot.threads {
        thread.app_requests.clear();
    }
    let project_id = sample.snapshot.projects[0].id;
    let thread_id = sample.snapshot.threads[0].id;
    let work_req = a206_core::app::AppRequest {
        id: Id::new_v4(),
        call: Id::new_v4().to_string(),
        at: 10,
        request: a206_core::app::ChangeRequest {
            place: a206_core::app::Place::Work.name().to_owned(),
            id: Some(project_id.to_string()),
            why: "Review this project's work board.".to_owned(),
            changes: Vec::new(),
            details: Some("Check the top ticket.".to_owned()),
        },
        state: a206_core::app::AppRequestState::Open,
    };
    let work_req_id = work_req.id;
    sample.snapshot.threads[0].app_requests.push(work_req);

    // Opening Work(None) defaults to the first project, so a request targeting
    // that project's ID must appear on the Work page.
    let mut driver = open(sample, Place::Work(None), cx);
    assert!(driver.shows("Mark done"));
    driver.click("Mark done");
    assert_eq!(
        driver.sent_once(),
        Command::SettleAppRequest {
            thread: thread_id,
            request: work_req_id,
            settle: a206_core::app::Settle::Done,
        }
    );
}

#[gpui_kit::test]
fn chat_wide_requests_stay_visible_with_open_conversation_and_requests_stack_scrolls(
    cx: &mut TestAppContext,
) {
    let (mut sample, thread_id) = models_read_again();
    for thread in &mut sample.snapshot.threads {
        thread.app_requests.clear();
    }
    let chat_req = a206_core::app::AppRequest {
        id: Id::new_v4(),
        call: Id::new_v4().to_string(),
        at: 10,
        request: a206_core::app::ChangeRequest {
            place: a206_core::app::Place::Conversations.name().to_owned(),
            id: None,
            why: "Organize pinned conversations.".to_owned(),
            changes: Vec::new(),
            details: Some("Pin the release thread.".to_owned()),
        },
        state: a206_core::app::AppRequestState::Open,
    };
    let chat_req_id = chat_req.id;
    sample.snapshot.threads[0].app_requests.push(chat_req);

    // Chat-wide requests must remain visible even when a conversation is open.
    let mut driver = open(sample, Place::Chat(Some(thread_id)), cx);
    assert!(driver.shows("Mark done"));
    driver.click("Mark done");
    assert_eq!(
        driver.sent_once(),
        Command::SettleAppRequest {
            thread: sample_first_thread(&driver),
            request: chat_req_id,
            settle: a206_core::app::Settle::Done,
        }
    );

    // Multiple tall requests targeting Settings → Connections must stay bounded
    // so page controls beneath remain inside the window viewport.
    driver.snapshot(|snapshot| {
        snapshot.threads[0].app_requests.clear();
        for idx in 0..8 {
            snapshot.threads[0]
                .app_requests
                .push(a206_core::app::AppRequest {
                    id: Id::new_v4(),
                    call: Id::new_v4().to_string(),
                    at: 20 + idx,
                    request: a206_core::app::ChangeRequest {
                        place: a206_core::app::Place::Connections.name().to_owned(),
                        id: None,
                        why: format!("Request #{idx}: long manual provider instructions."),
                        changes: Vec::new(),
                        details: Some("Step 1. Step 2. Step 3. Step 4.".repeat(6)),
                    },
                    state: a206_core::app::AppRequestState::Open,
                });
        }
    });
    driver.go(Place::Settings(crate::places::Section::Connections));
    let add_bounds = driver.cx.debug_bounds("Add a provider…").unwrap();
    assert!(
        add_bounds.bottom() <= gpui_kit::px(1600.),
        "pending requests pushed page controls out of viewport: {add_bounds:?}"
    );
}

fn sample_first_thread(driver: &Driver<'_>) -> Id {
    driver
        .gateway
        .read_with(driver.cx, |gw, _| gw.snapshot.threads[0].id)
}

#[gpui_kit::test]
fn staffed_native_details_locks_budgets_and_tool_permissions(cx: &mut TestAppContext) {
    let (mut sample, thread_id) = models_read_again();
    {
        let thread = sample
            .snapshot
            .threads
            .iter_mut()
            .find(|t| t.id == thread_id)
            .unwrap();
        thread.backend = CodingBackend::Native;
        thread.agent = Some(Box::new(a206_core::agents::ThreadAgent {
            id: words(),
            name: "Staffed".to_owned(),
            digest: words(),
            role: "Reviewer".to_owned(),
            personality: None,
            instructions: String::new(),
            skills: vec![],
            deleted: false,
        }));
    }
    answering(&mut sample, move |cmd| match cmd {
        Command::ListTools { thread } if *thread == thread_id => {
            Some(a206_core::Reply::Tools(a206_core::ToolList {
                tools: vec![a206_core::ToolOffer {
                    name: "ext__workspace__write_file".to_owned(),
                    description: "Write text.".to_owned(),
                    capabilities: [Capability::WriteWorkspace].into(),
                    missing: std::collections::BTreeSet::new(),
                    permission: None,
                    host_permission: a206_core::ToolPermission::Allow,
                    default: Some(a206_core::ToolPermission::Ask),
                    effective: a206_core::ToolPermission::Ask,
                }],
                unavailable: Vec::new(),
            }))
        }
        _ => None,
    });
    let mut driver = open(sample, Place::Chat(Some(thread_id)), cx);
    driver.click("Context widget");
    assert_eq!(driver.sent_once(), Command::ListTools { thread: thread_id });

    // Staffed Native conversation hides per-tool permission pickers and blocks saving budgets.
    driver.click("Tool permissions…");
    assert!(driver.shows("Filter tools"));
    assert!(!driver.shows("Tool permission ext__workspace__write_file"));
    driver.press("escape");
    driver.settle();
    driver.click("Save limits");
    assert!(driver.sent().is_empty());
}

#[gpui_kit::test]
fn rejected_at_path_attachment_restores_original_draft(cx: &mut TestAppContext) {
    let (mut sample, thread_id) = models_read_again();
    answering(&mut sample, move |cmd| match cmd {
        Command::SuggestPaths { partial, .. } if partial == "bin" => {
            Some(a206_core::Reply::PathSuggestions(vec![
                a206_core::PathSuggestion {
                    path: "bin/archive.bin".to_owned(),
                    kind: a206_core::PathKind::File,
                },
            ]))
        }
        Command::AttachPaths { .. } => {
            // Simulate gateway returning an empty accepted set (file rejected).
            Some(a206_core::Reply::AttachedPaths(a206_core::AttachedPaths {
                attachments: Vec::new(),
                images: Vec::new(),
            }))
        }
        _ => None,
    });
    let mut driver = open(sample, Place::Chat(Some(thread_id)), cx);
    driver.click("Message");
    driver.cx.simulate_input("Check @bin");
    driver.draw();
    let _ = driver.sent();
    assert!(driver.shows("path-suggestion-0"));
    driver.click("path-suggestion-0");

    // Sending now must carry the restored "Check @bin" draft instead of bare "Check".
    let _ = driver.sent();
    driver.click("Message");
    driver.press("enter");
    assert!(matches!(
        driver.sent_once(),
        Command::Send { ref text, .. } if text == "Check @bin"
    ));
}

#[gpui_kit::test]
fn default_first_agent_shows_targeted_app_request(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    for thread in &mut sample.snapshot.threads {
        thread.app_requests.clear();
    }
    let a206_core::Reply::Agents(listed) = (sample.answers)(&Command::Agents).unwrap() else {
        panic!("sample must answer Command::Agents");
    };
    let agent_id = listed.agents[0].id.clone();
    let agent_req = a206_core::app::AppRequest {
        id: Id::new_v4(),
        call: Id::new_v4().to_string(),
        at: 10,
        request: a206_core::app::ChangeRequest {
            place: a206_core::app::Place::Agent.name().to_owned(),
            id: Some(agent_id),
            why: "Update first agent staffing.".to_owned(),
            changes: Vec::new(),
            details: Some("Adjust model access.".to_owned()),
        },
        state: a206_core::app::AppRequestState::Open,
    };
    let agent_req_id = agent_req.id;
    let origin_thread = sample.snapshot.threads[0].id;
    sample.snapshot.threads[0].app_requests.push(agent_req);

    // Opening Agents without clicking an agent falls back to the first loaded
    // agent and must surface open requests targeting that agent ID.
    let mut driver = open(sample, Place::Agents, cx);
    assert!(driver.shows("Mark done"));
    driver.click("Mark done");
    assert_eq!(
        driver.sent_once(),
        Command::SettleAppRequest {
            thread: origin_thread,
            request: agent_req_id,
            settle: a206_core::app::Settle::Done,
        }
    );
}

#[gpui_kit::test]
fn leaving_acp_agent_for_provider_with_stale_model_stays_on_provider(cx: &mut TestAppContext) {
    let (mut sample, finished) = models_read_again();
    let agent = sample.snapshot.settings.backends[0].agent.clone().unwrap();
    let provider_id = sample.snapshot.catalogs[1].provider;
    let listed_model = sample.snapshot.catalogs[1].models[2].clone();
    let stale_model = a206_core::ModelKey {
        provider: provider_id,
        model: format!("removed-{}", Id::new_v4().simple()),
    };
    {
        let thread = sample
            .snapshot
            .threads
            .iter_mut()
            .find(|t| t.id == finished)
            .unwrap();
        thread.backend = CodingBackend::Acp;
        thread.acp_agent = Some(agent.id);
        thread.model = Some(stale_model);
    }
    answering(&mut sample, |command| {
        matches!(command, Command::ConfigureThread { .. }).then_some(Reply::Ok)
    });
    let mut driver = open(sample, Place::Chat(Some(finished)), cx);
    driver.click("Provider");
    driver.click("menu:Work account");
    // Must not bounce back by calling ConfigureThread with the stale model.
    assert_eq!(
        driver.sent_once(),
        Command::RefreshCatalog {
            provider: provider_id
        }
    );
    // Sending is blocked while waiting for a listed model to be chosen.
    driver.click("Message");
    driver.cx.simulate_input("hello");
    driver.press("enter");
    assert_eq!(driver.sent(), []);

    // Once a listed model is chosen, configure and switch back to Native.
    pick_model(&mut driver, &listed_model.name);
    let sent = driver.sent();
    assert!(
        matches!(&sent[..], [
            Command::ConfigureThread { model: Some(chosen), .. },
            Command::SetBackend { thread, backend: CodingBackend::Native, .. },
        ] if *chosen == listed_model.key && *thread == finished),
        "{sent:?}"
    );
}

#[gpui_kit::test]
fn leaving_acp_agent_for_provider_with_listed_model_switches_backend_directly(
    cx: &mut TestAppContext,
) {
    let (mut sample, finished) = models_read_again();
    let agent = sample.snapshot.settings.backends[0].agent.clone().unwrap();
    let provider_id = sample.snapshot.catalogs[1].provider;
    let listed_model = sample.snapshot.catalogs[1].models[2].clone();
    {
        let thread = sample
            .snapshot
            .threads
            .iter_mut()
            .find(|t| t.id == finished)
            .unwrap();
        thread.backend = CodingBackend::Acp;
        thread.acp_agent = Some(agent.id);
        thread.model = Some(listed_model.key.clone());
    }
    let mut driver = open(sample, Place::Chat(Some(finished)), cx);
    driver.click("Provider");
    driver.click("menu:Work account");
    let sent = driver.sent();
    assert!(
        sent.iter().any(|cmd| matches!(
            cmd,
            Command::SetBackend { thread, backend: CodingBackend::Native, .. }
                if *thread == finished
        )),
        "expected SetBackend(Native), got {sent:?}"
    );
    assert!(
        !sent
            .iter()
            .any(|cmd| matches!(cmd, Command::ConfigureThread { .. })),
        "should not send redundant ConfigureThread when model is unchanged: {sent:?}"
    );
    assert!(
        sent.iter().any(|cmd| matches!(
            cmd,
            Command::RefreshCatalog { provider } if *provider == provider_id
        )),
        "expected RefreshCatalog, got {sent:?}"
    );
}

#[gpui_kit::test]
fn conversation_rerenders_when_thread_metadata_changes_without_message_changes(
    cx: &mut TestAppContext,
) {
    let (sample, id) = one("Initial title");
    let mut driver = open(sample, Place::Chat(Some(id)), cx);
    assert!(!driver.shows("Copy error"));

    let failure_msg = words();
    driver.snapshot(|snapshot| {
        let thread = snapshot.threads.iter_mut().find(|t| t.id == id).unwrap();
        thread.state = RunState::Failed;
        thread.error = Some(ErrorReport::new(ErrorKind::Provider, failure_msg.clone()));
    });
    assert!(
        driver.shows("Copy error"),
        "expected failure notice after state/error update without changing messages"
    );
    driver.click("Copy error");
    let copied = driver
        .cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default();
    assert!(
        copied.contains("Run failed") && copied.contains(&failure_msg),
        "expected copied failure notice, got {copied:?}"
    );
}
