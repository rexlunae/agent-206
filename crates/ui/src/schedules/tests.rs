use super::form::ArgField;
use super::history::RunList;
use super::*;
use a206_core::{
    Delivery, ErrorKind, ErrorReport, JobAuthor, JobKind, JobOutcome, JobRun, Mode, PluginSummary,
    Schedule, Thread,
    extension::{ParamKind, ParamSpec, TriggerSpec, Value},
    schedule::format_interval,
};

/// A value the test does not choose by hand.
fn arbitrary(range: u64) -> u64 {
    (Uuid::new_v4().as_u128() % u128::from(range)) as u64
}

fn job(thread: Uuid) -> Job {
    let at = 86_400 + arbitrary(4_000_000_000);
    Job {
        kind: a206_core::JobKind::Message,
        id: Uuid::new_v4(),
        name: format!("job-{}", Uuid::new_v4().simple()),
        thread,
        text: format!("text-{}", Uuid::new_v4().simple()),
        schedule: Schedule::At { at },
        enabled: true,
        created: at - 1,
        next: Some(at),
        last: None,
        author: JobAuthor::User,
        history: 0,
        deliver_to: None,
        cursor: None,
    }
}

fn render(snapshot: Snapshot) -> String {
    crate::route::tests::render_page(snapshot, || rsx! { ScheduledMessages {} })
}

#[test]
fn jobs_show_their_conversation_author_state_and_refusal() {
    let thread = Thread::new(format!("t-{}", Uuid::new_v4().simple()), Mode::Chat);
    let refusal = format!("busy-{}", Uuid::new_v4().simple());
    let mut refused = job(thread.id);
    refused.last = Some(JobRun {
        id: Uuid::new_v4(),
        at: refused.created,
        outcome: JobOutcome::Refused(ErrorReport::new(ErrorKind::Conflict, refusal.clone())),
        ended: None,
        delivery: None,
    });
    let mut paused = job(thread.id);
    paused.enabled = false;
    paused.next = None;
    paused.author = JobAuthor::Agent { thread: thread.id };
    let orphan = job(Uuid::new_v4());
    let mut snapshot = crate::empty_snapshot();
    snapshot.threads = vec![thread.clone()];
    snapshot.jobs = vec![paused.clone(), refused.clone(), orphan.clone()];
    let html = render(snapshot);
    for job in [&refused, &paused, &orphan] {
        assert!(
            html.contains(&job.name) && html.contains(&job.text),
            "{html}"
        );
    }
    assert!(
        html.contains(&format!("/conversations/{}", thread.id)),
        "{html}"
    );
    assert_eq!(
        html.matches(&thread.title).count(),
        2,
        "two links; the form waits for its dialog"
    );
    assert!(html.contains("a conversation that no longer exists"));
    assert!(
        html.contains("Not sent") && html.contains(&refusal),
        "{html}"
    );
    assert!(html.contains("with your approval"), "{html}");
    assert_eq!(html.matches(">Resume<").count(), 1, "{html}");
    assert_eq!(html.matches(">Pause<").count(), 2, "{html}");
    // A paused job is listed after every pending one.
    assert!(html.find(&paused.name) > html.find(&refused.name));
    assert!(html.find(&paused.name) > html.find(&orphan.name));
}

#[test]
fn an_empty_page_says_so_and_offers_the_form() {
    let html = render(crate::empty_snapshot());
    assert!(html.contains("Nothing scheduled"), "{html}");
    assert!(html.contains("Schedule a message"), "{html}");
}

#[test]
fn heartbeat_checks_show_their_checklist_and_whether_anything_needed_attention() {
    let thread = Thread::new(format!("t-{}", Uuid::new_v4().simple()), Mode::Chat);
    let heartbeat = |outcome: JobOutcome| {
        let mut job = job(thread.id);
        job.kind = JobKind::Heartbeat;
        job.text = String::new();
        job.last = Some(JobRun {
            id: Uuid::new_v4(),
            at: job.created,
            outcome,
            ended: None,
            delivery: None,
        });
        job
    };
    let mut snapshot = crate::empty_snapshot();
    snapshot.threads = vec![thread.clone()];
    snapshot.jobs = vec![heartbeat(JobOutcome::Quiet)];
    let quiet = render(snapshot.clone());
    assert!(
        quiet.contains("Heartbeat check") && quiet.contains("HEARTBEAT.md"),
        "{quiet}"
    );
    assert!(quiet.contains("Nothing needed attention"), "{quiet}");
    assert!(!quiet.contains("Needs attention"), "{quiet}");
    snapshot.jobs = vec![heartbeat(JobOutcome::Complete)];
    let alert = render(snapshot.clone());
    assert!(alert.contains("Needs attention"), "{alert}");
    // A message job that completes is simply complete.
    let mut message = job(thread.id);
    message.last = heartbeat(JobOutcome::Complete).last;
    snapshot.jobs = vec![message];
    let plain = render(snapshot);
    assert!(
        plain.contains(">Complete<") && !plain.contains("Needs attention"),
        "{plain}"
    );
}

fn render_runs(runs: Vec<JobRun>) -> String {
    #[derive(Props, Clone, PartialEq)]
    struct Fixture {
        runs: Vec<JobRun>,
    }
    fn app(props: Fixture) -> Element {
        rsx! { RunList { runs: props.runs, kind: JobKind::Message } }
    }
    let mut dom = VirtualDom::new_with_props(app, Fixture { runs });
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

#[test]
fn run_history_shows_each_run_and_marks_unrecorded_ends() {
    assert!(render_runs(vec![]).contains("It has not run yet."));
    let at = 86_400 + arbitrary(4_000_000_000);
    let took = 1 + arbitrary(3_000);
    let refusal = format!("busy-{}", Uuid::new_v4().simple());
    let current = JobRun::start(at + took + 1);
    let unrecorded = JobRun {
        outcome: JobOutcome::Unrecorded,
        ..JobRun::start(at)
    };
    let refused = JobRun {
        outcome: JobOutcome::Refused(ErrorReport::new(ErrorKind::Conflict, refusal.clone())),
        ended: Some(at + took),
        ..JobRun::start(at)
    };
    let html = render_runs(vec![current, refused, unrecorded]);
    assert_eq!(
        html.matches("Ended; result not recorded").count(),
        1,
        "{html}"
    );
    assert!(html.contains("Running"), "{html}");
    assert!(html.contains(&refusal), "{html}");
    assert!(
        html.contains(&format!("took {}", format_interval(took))),
        "{html}"
    );
}

#[test]
fn run_history_shows_whether_each_reply_was_posted() {
    let at = 86_400 + arbitrary(4_000_000_000);
    let parts = 2 + arbitrary(8);
    let refusal = format!("gone-{}", Uuid::new_v4().simple());
    let run = |delivery| JobRun {
        outcome: JobOutcome::Complete,
        delivery: Some(delivery),
        ..JobRun::start(at)
    };
    let html = render_runs(vec![
        run(Delivery::Sent { parts: 1 }),
        run(Delivery::Sent { parts }),
        run(Delivery::Failed(ErrorReport::new(
            ErrorKind::NotFound,
            refusal.clone(),
        ))),
        run(Delivery::Posting),
        run(Delivery::Unrecorded),
        JobRun::start(at),
    ]);
    assert_eq!(html.matches("Reply posted<").count(), 1, "{html}");
    assert_eq!(html.matches("Posting reply").count(), 1, "{html}");
    assert_eq!(html.matches("it may not have arrived").count(), 1, "{html}");
    assert!(
        html.contains(&format!("Reply posted in {parts} parts")),
        "{html}"
    );
    assert_eq!(html.matches("Reply not posted").count(), 2, "{html}");
    assert!(html.contains(&refusal), "{html}");
}

fn plugin(enabled: bool, trigger: &TriggerSpec) -> PluginSummary {
    PluginSummary {
        id: format!("x.{}", Uuid::new_v4().simple()),
        name: format!("Watcher {}", Uuid::new_v4().simple()),
        description: String::new(),
        capabilities: Default::default(),
        enabled,
        version: "1.0.0".into(),
        granted: Default::default(),
        tools: vec![],
        panels: vec![],
        triggers: vec![trigger.clone()],
        hooks: vec![],
        hosts: vec![],
        source: Default::default(),
    }
}

fn spec(params: Vec<ParamSpec>) -> TriggerSpec {
    TriggerSpec {
        name: format!("t{}", Uuid::new_v4().simple()),
        description: format!("Fires when {}.", Uuid::new_v4().simple()),
        capabilities: Default::default(),
        params,
        side_effects: false,
        whole_output: false,
    }
}

fn param(kind: ParamKind, required: bool) -> ParamSpec {
    ParamSpec {
        name: format!("p{}", Uuid::new_v4().simple()),
        kind,
        description: String::new(),
        required,
    }
}

#[test]
fn parameter_controls_match_the_declared_type() {
    #[component]
    fn Fields() -> Element {
        rsx! {
            ArgField { param: param(ParamKind::Boolean, false), value: "false".to_string(), oninput: |_| {} }
            ArgField { param: param(ParamKind::Integer, true), value: "3".to_string(), oninput: |_| {} }
            ArgField { param: param(ParamKind::Number, false), value: "2.5".to_string(), oninput: |_| {} }
            ArgField { param: param(ParamKind::Object, true), value: String::new(), oninput: |_| {} }
        }
    }
    let mut dom = VirtualDom::new(Fields);
    dom.rebuild_in_place();
    let html = dioxus_ssr::render(&dom);
    assert!(
        html.contains("role=\"combobox\"")
            && html.contains("Not set")
            && html.contains("Yes")
            && html.contains("No")
    );
    assert_eq!(html.matches("type=\"number\"").count(), 2);
    assert!(html.contains("step=\"1\"") && html.contains("step=\"any\""));
    assert!(!html.contains("type=\"text\""));
    assert!(html.contains("structured argument"));
}

#[test]
fn trigger_checks_show_their_extension_arguments_and_whether_they_fired() {
    let thread = Thread::new(format!("t-{}", Uuid::new_v4().simple()), Mode::Chat);
    let url = param(ParamKind::String, true);
    let trigger = spec(vec![url.clone()]);
    let watcher = plugin(true, &trigger);
    let value = format!("https://{}.example/", Uuid::new_v4().simple());
    let check = |outcome: JobOutcome| {
        let mut job = job(thread.id);
        job.kind = JobKind::Trigger {
            extension: watcher.id.clone(),
            trigger: trigger.name.clone(),
            args: [(url.name.clone(), Value::Str(value.clone()))].into(),
        };
        job.last = Some(JobRun {
            outcome,
            ..JobRun::start(job.created)
        });
        job
    };
    let mut snapshot = crate::empty_snapshot();
    snapshot.threads = vec![thread.clone()];
    snapshot.plugins = vec![watcher.clone()];
    snapshot.jobs = vec![check(JobOutcome::Quiet)];
    let quiet = render(snapshot.clone());
    for part in [
        "Trigger check",
        watcher.name.as_str(),
        trigger.description.as_str(),
        url.name.as_str(),
        value.as_str(),
        snapshot.jobs[0].text.as_str(),
        "Did not fire",
    ] {
        assert!(quiet.contains(part), "{part} in {quiet}");
    }
    snapshot.jobs = vec![check(JobOutcome::Complete)];
    let fired = render(snapshot.clone());
    assert!(fired.contains("Fired; answered"), "{fired}");
    // An extension that was removed is named, and its runs are refused.
    snapshot.plugins.clear();
    let gone = render(snapshot);
    assert!(
        gone.contains(&watcher.id) && gone.contains("not installed"),
        "{gone}"
    );
}

mod trigger_tests {
    use super::*;
    use crate::route::tests::Live;
    use a206_core::{
        Command, Reply,
        tickets::{TicketKind, TicketPriority},
        triggers::{
            Firing, FiringOutcome, TicketChangeKind, TicketTemplate, Trigger, TriggerAction,
            TriggerAuthor, TriggerCursor, TriggerPage, TriggerSource,
        },
    };

    fn unique(what: &str) -> String {
        format!("{what}-{}", Uuid::new_v4().simple())
    }

    fn hourly() -> Schedule {
        Schedule::Every {
            seconds: 3_600 * (1 + arbitrary(48)),
            anchor: None,
        }
    }

    fn trigger(project: Uuid, source: TriggerSource, action: TriggerAction) -> Trigger {
        let created = 86_400 + arbitrary(4_000_000_000);
        Trigger {
            id: Uuid::new_v4(),
            name: unique("trigger"),
            project,
            agent: "rae".into(),
            source,
            action,
            enabled: true,
            author: TriggerAuthor::User,
            created,
            next: Some(created + 3_600),
            last: None,
            opened: None,
            cursor: None,
            revision: 1,
        }
    }

    fn ticket_action(title: &str) -> TriggerAction {
        TriggerAction::OpenTicket {
            template: TicketTemplate {
                kind: TicketKind::Task,
                title: title.to_owned(),
                brief: String::new(),
                acceptance: vec![],
                priority: TicketPriority::Normal,
                parent: None,
                links: vec![],
            },
            coalesce: true,
        }
    }

    /// The Schedules page as the gateway lists `pages` of triggers, each page
    /// after the one before.
    fn page_with(snapshot: Snapshot, pages: Vec<Vec<Trigger>>) -> Live {
        let cursors: Vec<Option<TriggerCursor>> = std::iter::once(None)
            .chain(pages.iter().map(|page| {
                page.last().map(|t| TriggerCursor {
                    created: t.created,
                    id: t.id,
                })
            }))
            .collect();
        let mut app = Live::app_answering("/schedules", snapshot, move |command| {
            let Command::Triggers {
                project: None,
                after,
            } = command
            else {
                return None;
            };
            let n = cursors.iter().position(|cursor| cursor == after)?;
            let triggers = pages.get(n)?.clone();
            let next = cursors
                .get(n + 1)
                .copied()
                .flatten()
                .filter(|_| n + 1 < pages.len());
            Some(Reply::Triggers(TriggerPage { triggers, next }))
        });
        app.work();
        app
    }

    #[test]
    fn triggers_show_what_fires_them_what_they_do_and_how_they_went() {
        let (mut snapshot, project) = crate::agents::tests::staffed();
        let mut conversation = Thread::new(unique("conversation"), Mode::Code);
        conversation.project = Some(project);
        snapshot.threads.push(conversation.clone());
        let refusal = unique("no-checklist");
        let opens = unique("ticket");
        let mut heartbeat = trigger(
            project,
            TriggerSource::Heartbeat { schedule: hourly() },
            ticket_action(&opens),
        );
        heartbeat.last = Some(Firing {
            id: Uuid::new_v4(),
            at: heartbeat.created,
            due: None,
            by_hand: true,
            chain: vec![],
            outcome: FiringOutcome::Refused(ErrorReport::new(ErrorKind::NotFound, refusal.clone())),
            ended: Some(heartbeat.created),
            delivery: None,
        });
        let text = unique("message");
        let mut check = trigger(
            project,
            TriggerSource::ExtensionCheck {
                schedule: hourly(),
                extension: unique("extension"),
                check: unique("check"),
                args: Default::default(),
            },
            TriggerAction::SendMessage {
                conversation: conversation.id,
                text: text.clone(),
                deliver_to: None,
            },
        );
        check.enabled = false;
        check.next = None;
        let mut watcher = trigger(
            project,
            TriggerSource::TicketEvent {
                on: [TicketChangeKind::Closed].into(),
                filter: Default::default(),
            },
            ticket_action(&unique("ticket")),
        );
        watcher.next = None;
        watcher.author = TriggerAuthor::Agent("rae".into());
        // Listed over two pages; both show.
        let app = page_with(
            snapshot,
            vec![
                vec![heartbeat.clone(), check.clone()],
                vec![watcher.clone()],
            ],
        );
        let html = app.html();
        for trigger in [&heartbeat, &check, &watcher] {
            assert!(html.contains(&trigger.name), "{html}");
        }
        assert!(html.contains("after reading HEARTBEAT.md"), "{html}");
        assert!(html.contains(&opens), "{html}");
        assert!(
            html.contains("Refused") && html.contains(&refusal),
            "{html}"
        );
        assert!(
            html.contains(&format!("/conversations/{}", conversation.id)) && html.contains(&text),
            "{html}"
        );
        assert!(html.contains("When a ticket is closed"), "{html}");
        assert!(html.contains("Waiting for a ticket change."), "{html}");
        assert!(html.contains("Added by rae, with your approval"), "{html}");
        assert!(
            html.contains(">Resume<") && html.contains(">Fire now<"),
            "{html}"
        );
        // Paused ones come last.
        assert!(html.find(&check.name) > html.find(&watcher.name), "{html}");
    }

    #[test]
    fn no_triggers_says_so_and_offers_the_form() {
        let (snapshot, _) = crate::agents::tests::staffed();
        let mut app = page_with(snapshot, vec![vec![]]);
        let html = app.html();
        assert!(html.contains("No triggers"), "{html}");
        // The form opens in a dialog, offering the staffed agent's project.
        app.click("fc-btn--primary fc-btn--sm");
        app.work();
        let html = app.html();
        for part in [
            "Add a trigger",
            "What makes the trigger fire",
            "Shipyard",
            "Give it a name.",
        ] {
            assert!(html.contains(part), "{part} in {html}");
        }
    }
}
