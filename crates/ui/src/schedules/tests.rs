use super::form::{ArgField, Kind, form_schedule};
use super::history::RunList;
use super::*;
use a206_core::{
    ErrorKind, ErrorReport, JobAuthor, JobKind, JobRun, Mode, ScheduleInputError, Thread,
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
fn the_form_builds_exactly_the_schedule_it_shows() {
    let seconds = 60 + arbitrary(1_000_000);
    let blank = |kind| form_schedule(kind, "", "", "", "", "");
    for kind in Kind::ALL {
        assert!(blank(kind).is_none(), "nothing typed is not an error");
    }
    let every = form_schedule(Kind::Every, "", "", "", &format_interval(seconds), "");
    assert_eq!(
        every.unwrap().unwrap(),
        Schedule::Every {
            seconds,
            anchor: None
        }
    );
    assert!(matches!(
        form_schedule(Kind::Every, "", "", "", "soon", ""),
        Some(Err(ScheduleInputError::Duration { .. }))
    ));
    let at = 86_400 + arbitrary(4_000_000_000);
    let civil = Timestamp::from_second(at as i64)
        .unwrap()
        .to_zoned(TimeZone::UTC)
        .datetime();
    let once = form_schedule(
        Kind::Once,
        &civil.date().to_string(),
        &civil.time().strftime("%H:%M").to_string(),
        "UTC",
        "",
        "",
    );
    assert_eq!(once.unwrap().unwrap(), Schedule::At { at: at - at % 60 });
    let expression = format!("{} 9 * * *", arbitrary(60));
    for (zone, expected) in [("", None), (" UTC ", Some("UTC".to_owned()))] {
        assert_eq!(
            form_schedule(Kind::Cron, "", "", zone, "", &expression)
                .unwrap()
                .unwrap(),
            Schedule::Cron {
                expression: expression.clone(),
                zone: expected
            }
        );
    }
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

#[test]
fn a_job_offers_each_configured_destination_and_keeps_a_withdrawn_one() {
    let (hook, bot, chat, gone) = (
        format!("h-{}", Uuid::new_v4().simple()),
        format!("b-{}", Uuid::new_v4().simple()),
        format!("c-{}", Uuid::new_v4().simple()),
        format!("g-{}", Uuid::new_v4().simple()),
    );
    let destinations = vec![hook.clone(), format!("{bot}/{chat}")];
    let values = |choices: Vec<SelectChoice>| {
        choices
            .into_iter()
            .map(|c| (c.value, c.label))
            .collect::<Vec<_>>()
    };
    let offered = values(delivery_choices(&destinations, Some(&hook)));
    assert_eq!(offered.len(), 3, "{offered:?}");
    assert_eq!(offered[0].0, NOWHERE);
    assert_eq!(offered[2].0, format!("{bot}/{chat}"));
    let kept = values(delivery_choices(&destinations, Some(&gone)));
    assert_eq!(kept.len(), 4, "{kept:?}");
    assert_eq!(kept[3].0, gone);
    assert!(kept[3].1.contains("no longer configured"), "{kept:?}");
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
fn only_enabled_extensions_offer_their_triggers() {
    let (on, off) = (spec(vec![]), spec(vec![]));
    let plugins = vec![plugin(true, &on), plugin(false, &off)];
    let choices = send_choices(&plugins);
    let triggers: Vec<_> = choices
        .iter()
        .filter_map(|(choice, label)| match choice {
            Sends::Trigger { extension, spec } => Some((extension, spec, label)),
            _ => None,
        })
        .collect();
    assert_eq!(triggers.len(), 1, "{choices:?}");
    let (extension, offered, label) = triggers[0];
    assert_eq!((extension, offered), (&plugins[0].id, &on));
    assert!(label.contains(&plugins[0].name) && label.contains(&on.name));
    // Every choice has its own key, so the field can tell them apart.
    let keys: std::collections::BTreeSet<_> = choices.iter().map(|(c, _)| c.key()).collect();
    assert_eq!(keys.len(), choices.len());
}

#[test]
fn trigger_fields_become_arguments_of_their_declared_kinds() {
    let (text, number, flag, ratio, optional) = (
        param(ParamKind::String, true),
        param(ParamKind::Integer, false),
        param(ParamKind::Boolean, false),
        param(ParamKind::Number, false),
        param(ParamKind::String, false),
    );
    let params = vec![
        text.clone(),
        number.clone(),
        flag.clone(),
        ratio.clone(),
        optional.clone(),
    ];
    let value = Uuid::new_v4().to_string();
    let count = arbitrary(1_000_000) as i64;
    let mut inputs = std::collections::BTreeMap::new();
    inputs.insert(text.name.clone(), format!(" {value} "));
    inputs.insert(number.name.clone(), format!(" {count} "));
    inputs.insert(flag.name.clone(), "true".into());
    inputs.insert(ratio.name.clone(), "0.5".into());
    inputs.insert(optional.name.clone(), "  ".into());
    let args = trigger_args(&params, &inputs).unwrap();
    // A string keeps its spaces; a parsed value does not need them gone.
    assert_eq!(args[&text.name], Value::Str(format!(" {value} ")));
    assert_eq!(args[&number.name], Value::Int(count));
    assert_eq!(args[&flag.name], Value::Bool(true));
    assert_eq!(args[&ratio.name], Value::Float(0.5));
    assert!(!args.contains_key(&optional.name), "{args:?}");

    inputs.insert(number.name.clone(), "many".into());
    assert_eq!(
        trigger_args(&params, &inputs),
        Err(ArgInputError::Kind {
            name: number.name.clone(),
            kind: ParamKind::Integer
        })
    );
    inputs.remove(&text.name);
    assert_eq!(
        trigger_args(&params, &inputs),
        Err(ArgInputError::Missing(text.name.clone()))
    );
    let list = param(ParamKind::Array, false);
    let mut listed = std::collections::BTreeMap::new();
    listed.insert(list.name.clone(), "[1]".into());
    assert_eq!(
        trigger_args(std::slice::from_ref(&list), &listed),
        Err(ArgInputError::Structured(list.name))
    );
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
    use super::super::{
        trigger_form::{Answers, Does, Fires, Incomplete, draft, fire_choices, still_offered},
        triggers::{describe_source, ran_out},
    };
    use super::*;
    use crate::route::tests::Live;
    use a206_core::{
        Command, Reply,
        extension::TriggerSpec,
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

    fn answers(project: Uuid) -> Answers {
        Answers {
            name: unique("name"),
            project: Some(project),
            agent: Some("rae".into()),
            fires: Fires::Clock,
            inputs: Default::default(),
            changes: vec![],
            does: Does::OpenTicket,
            title: unique("title"),
            brief: unique("brief"),
            priority: TicketPriority::High,
            coalesce: false,
            conversation: None,
            text: String::new(),
            deliver_to: None,
        }
    }

    #[test]
    fn a_spent_one_time_trigger_is_done_and_not_offered_to_resume() {
        let project = Uuid::new_v4();
        let at = 1_000 + arbitrary(1_000_000);
        let mut once = trigger(
            project,
            TriggerSource::Clock {
                schedule: Schedule::At { at },
            },
            ticket_action(&unique("title")),
        );
        let fired = |due: Option<u64>| Firing {
            id: Uuid::new_v4(),
            at,
            due,
            by_hand: due.is_none(),
            outcome: FiringOutcome::Opened {
                ticket: Uuid::new_v4(),
            },
            ended: Some(at),
            delivery: None,
            chain: vec![],
        };
        // Paused before the gateway fired it at its time: it can be resumed,
        // whatever this machine's clock says; the gateway decides.
        once.enabled = false;
        once.last = None;
        assert!(!ran_out(&once));
        once.last = Some(fired(None));
        assert!(!ran_out(&once));
        // Fired at its one time and paused by the gateway: done.
        once.last = Some(fired(Some(at)));
        assert!(ran_out(&once));
        once.enabled = true;
        assert!(!ran_out(&once));
        // A repeating schedule always has a next time.
        once.enabled = false;
        once.source = TriggerSource::Clock { schedule: hourly() };
        assert!(!ran_out(&once));
    }

    #[test]
    fn a_conversation_chosen_for_another_agent_is_no_choice() {
        let (mine, theirs) = (Uuid::new_v4(), Uuid::new_v4());
        let offered = vec![SelectChoice::new(mine.to_string(), unique("title"))];
        assert_eq!(still_offered(Some(mine), &offered), Some(mine));
        assert_eq!(still_offered(Some(theirs), &offered), None);
        assert_eq!(still_offered(None, &offered), None);
    }

    #[test]
    fn the_trigger_form_builds_exactly_the_draft_it_shows() {
        let project = Uuid::new_v4();
        let schedule = hourly();
        let made = draft(answers(project), Some(Ok(schedule.clone()))).unwrap();
        assert_eq!(
            made.source,
            TriggerSource::Clock {
                schedule: schedule.clone()
            }
        );
        let TriggerAction::OpenTicket { template, coalesce } = made.action else {
            panic!("not a ticket");
        };
        assert_eq!(template.priority, TicketPriority::High);
        assert!(!coalesce);
        // What is missing is said, one thing at a time.
        let missing = |change: &dyn Fn(&mut Answers)| {
            let mut answers = answers(project);
            change(&mut answers);
            draft(answers, Some(Ok(schedule.clone()))).unwrap_err()
        };
        assert_eq!(missing(&|a| a.name = " ".into()), Incomplete::Name);
        assert_eq!(missing(&|a| a.agent = None), Incomplete::Target);
        assert_eq!(missing(&|a| a.title = String::new()), Incomplete::Title);
        assert!(matches!(
            draft(answers(project), None),
            Err(Incomplete::Schedule(_))
        ));
        assert_eq!(
            missing(&|a| a.fires = Fires::TicketChange),
            Incomplete::Changes
        );
        // A ticket change needs no schedule.
        let mut changes = answers(project);
        changes.fires = Fires::TicketChange;
        changes.changes = vec![TicketChangeKind::Commented];
        assert!(matches!(
            draft(changes, None).unwrap().source,
            TriggerSource::TicketEvent { .. }
        ));
        // A message needs text, unless a check reports something to send.
        let conversation = Uuid::new_v4();
        let message = |a: &mut Answers| {
            a.does = Does::Message;
            a.conversation = Some(conversation);
        };
        assert_eq!(missing(&message), Incomplete::Text);
        assert_eq!(
            missing(&|a| {
                message(a);
                a.conversation = None;
            }),
            Incomplete::Conversation
        );
        let mut heartbeat = answers(project);
        message(&mut heartbeat);
        heartbeat.fires = Fires::Heartbeat;
        let made = draft(heartbeat, Some(Ok(schedule.clone()))).unwrap();
        assert_eq!(made.source, TriggerSource::Heartbeat { schedule });
        assert_eq!(
            made.action,
            TriggerAction::SendMessage {
                conversation,
                text: String::new(),
                deliver_to: None,
            }
        );
    }

    #[test]
    fn an_extension_check_is_offered_by_its_extension_and_named_by_it() {
        let (id, name, check) = (unique("ext"), unique("Name"), unique("check"));
        let spec = TriggerSpec {
            name: check.clone(),
            description: unique("description"),
            params: vec![],
            capabilities: Default::default(),
            side_effects: false,
            whole_output: false,
        };
        let mut plugin = PluginSummary {
            id: id.clone(),
            name: name.clone(),
            description: unique("description"),
            capabilities: Default::default(),
            enabled: true,
            version: String::new(),
            granted: Default::default(),
            tools: vec![],
            panels: vec![],
            triggers: vec![spec],
            hooks: vec![],
            hosts: vec![],
            source: Default::default(),
        };
        let offered = fire_choices(std::slice::from_ref(&plugin));
        assert!(
            offered.iter().any(
                |(fires, label)| matches!(fires, Fires::Check { extension, .. } if *extension == id)
                    && label.contains(&name)
            ),
            "{offered:?}"
        );
        let source = TriggerSource::ExtensionCheck {
            schedule: hourly(),
            extension: id.clone(),
            check: check.clone(),
            args: Default::default(),
        };
        let said = describe_source(&source, std::slice::from_ref(&plugin));
        assert!(said.contains(&name) && said.contains(&check), "{said}");
        plugin.enabled = false;
        assert!(
            !fire_choices(&[plugin])
                .iter()
                .any(|(fires, _)| matches!(fires, Fires::Check { .. }))
        );
    }
}
