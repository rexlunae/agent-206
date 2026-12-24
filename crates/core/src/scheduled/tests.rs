use super::form::*;
use super::*;
use crate::extension::{Args, ParamKind, ParamSpec, TriggerSpec};
use crate::schedule::{ScheduleInputError, parse_interval};
use crate::tickets::{TicketKind, TicketPriority, TicketStatus};
use crate::triggers::{Firing, Trigger, TriggerAction, TriggerAuthor, TriggerDraft, TriggerSource};
use std::collections::BTreeMap;
use uuid::Uuid;

/// A value the test does not choose by hand.
fn arbitrary(range: u64) -> u64 {
    (Uuid::new_v4().as_u128() % u128::from(range)) as u64
}

fn unique(what: &str) -> String {
    format!("{what}-{}", Uuid::new_v4().simple())
}

fn param(kind: ParamKind, required: bool) -> ParamSpec {
    ParamSpec {
        name: unique("param"),
        kind,
        description: String::new(),
        required,
    }
}

fn spec(params: Vec<ParamSpec>) -> TriggerSpec {
    TriggerSpec {
        name: unique("check"),
        description: unique("Fires when"),
        capabilities: Default::default(),
        params,
        side_effects: false,
        whole_output: false,
    }
}

fn plugin(enabled: bool, spec: &TriggerSpec) -> PluginSummary {
    PluginSummary {
        id: unique("ext"),
        name: unique("Watcher"),
        description: String::new(),
        capabilities: Default::default(),
        enabled,
        version: String::new(),
        granted: Default::default(),
        tools: vec![],
        panels: vec![],
        triggers: vec![spec.clone()],
        hooks: vec![],
        hosts: vec![],
        source: Default::default(),
    }
}

fn hourly(anchor: Option<u64>) -> Schedule {
    Schedule::Every {
        seconds: 3_600 * (1 + arbitrary(20)),
        anchor,
    }
}

fn trigger(draft: TriggerDraft) -> Trigger {
    Trigger {
        id: Uuid::new_v4(),
        name: draft.name,
        project: draft.project,
        agent: draft.agent,
        source: draft.source,
        action: draft.action,
        enabled: true,
        author: TriggerAuthor::User,
        created: arbitrary(4_000_000_000),
        next: None,
        last: None,
        opened: None,
        cursor: None,
        revision: 1,
    }
}

fn answers() -> Answers {
    let mut answers = Answers {
        name: unique("name"),
        project: Some(Uuid::new_v4()),
        agent: Some(unique("agent")),
        ..Answers::default()
    };
    answers.template.title = unique("title");
    answers
}

#[test]
fn a_daily_or_weekly_expression_is_said_in_words() {
    let zone = TimeZone::get("Europe/Paris").unwrap();
    let said = |expression: &str, named: Option<&str>| {
        let schedule = Schedule::Cron {
            expression: expression.to_owned(),
            zone: named.map(str::to_owned),
        };
        describe(&schedule, &zone)
    };
    let here = Some("Europe/Paris");
    assert_eq!(said("5 9 * * *", here), "Every day at 09:05");
    assert_eq!(said("0 9 * * 1-5", here), "Weekdays at 09:00");
    assert_eq!(said("0 18 * * 0,6", here), "Weekends at 18:00");
    assert_eq!(said("0 18 * * 0,4,1", here), "Mon, Thu and Sun at 18:00");
    assert_eq!(said("0 18 * * 7", here), "Sundays at 18:00");
    assert_eq!(said("0 9 * * *", Some("UTC")), "Every day at 09:00 in UTC");
    assert_eq!(
        said("0 9 * * *", None),
        "Every day at 09:00 in the gateway’s time zone"
    );
    // What is not one time on days of the week stays as it was written.
    for other in ["*/5 * * * *", "0 9 1 * *", "0 0 9 * * *", "0 9 * * MON"] {
        assert_eq!(said(other, here), format!("Cron `{other}`"));
    }
}

#[test]
fn an_interval_is_said_in_its_longest_whole_unit() {
    let said = |seconds| {
        let schedule = Schedule::Every {
            seconds,
            anchor: None,
        };
        describe(&schedule, &TimeZone::UTC)
    };
    assert_eq!(said(86_400), "Every day");
    assert_eq!(said(2 * 604_800), "Every 2 weeks");
    assert_eq!(said(5_400), "Every 90 minutes");
    assert_eq!(said(90), "Every 90 seconds");
    assert_eq!(said(5_401), "Every 1h 30m 1s");
}

#[test]
fn a_calendar_makes_exactly_the_time_and_days_it_shows() {
    assert_eq!(
        calendar_expression("09:25", None).as_deref(),
        Some("25 9 * * *")
    );
    assert_eq!(
        calendar_expression("18:05", Some(&[5, 1, 5, 0])).as_deref(),
        Some("5 18 * * 0,1,5")
    );
    for (time, days) in [
        ("", None),
        ("25:00", None),
        ("09:00:01", None),
        ("09:00:00.5", None),
        ("09:00", Some(&[][..])),
        ("09:00", Some(&[7][..])),
    ] {
        assert_eq!(calendar_expression(time, days), None);
    }
}

#[test]
fn an_interval_is_a_whole_number_of_its_unit_and_at_least_a_minute() {
    assert_eq!(IntervalUnit::Seconds.duration("59"), None);
    let seconds =
        |unit: IntervalUnit, amount| parse_interval(&unit.duration(amount).unwrap()).unwrap();
    assert_eq!(seconds(IntervalUnit::Seconds, "90"), 90);
    for (unit, expected) in [
        (IntervalUnit::Minutes, 120),
        (IntervalUnit::Hours, 7_200),
        (IntervalUnit::Days, 172_800),
        (IntervalUnit::Weeks, 1_209_600),
    ] {
        assert_eq!(seconds(unit, "2"), expected);
        for amount in ["", "-1", "0", "1e9", "1.5", "1h 5", "18446744073709551616"] {
            assert_eq!(unit.duration(amount), None);
        }
    }
}

#[test]
fn a_form_builds_exactly_the_schedule_it_shows() {
    let blank = Timing {
        every: String::new(),
        clock: String::new(),
        ..Timing::new(&TimeZone::UTC)
    };
    for repeats in Repeats::ALL {
        let blank = Timing {
            repeats,
            ..blank.clone()
        };
        assert!(blank.schedule().is_none(), "nothing typed is not an error");
    }
    let at = 86_400 + arbitrary(4_000_000_000);
    let civil = Timestamp::from_second(at as i64)
        .unwrap()
        .to_zoned(TimeZone::UTC)
        .datetime();
    let mut once = Timing {
        repeats: Repeats::Once,
        date: civil.date().to_string(),
        time: civil.time().strftime("%H:%M").to_string(),
        zone: "UTC".to_owned(),
        ..blank.clone()
    };
    assert_eq!(
        once.schedule().unwrap().unwrap(),
        Schedule::At { at: at - at % 60 }
    );
    once.zone = unique("Nowhere");
    assert!(matches!(
        once.schedule(),
        Some(Err(ScheduleInputError::Zone { .. }))
    ));
    let expression = format!("{} 9 * * *", arbitrary(60));
    for (zone, expected) in [("", None), (" UTC ", Some("UTC".to_owned()))] {
        let cron = Timing {
            repeats: Repeats::Cron,
            zone: zone.to_owned(),
            cron: expression.clone(),
            ..blank.clone()
        };
        assert_eq!(
            cron.schedule().unwrap().unwrap(),
            Schedule::Cron {
                expression: expression.clone(),
                zone: expected
            }
        );
    }
}

#[test]
fn a_form_that_edits_a_schedule_starts_with_what_it_says_and_keeps_it() {
    let zone = TimeZone::get("America/New_York").unwrap();
    let cron = |expression: &str| Schedule::Cron {
        expression: expression.to_owned(),
        zone: Some("Europe/Paris".to_owned()),
    };
    let anchor = arbitrary(4_000_000_000);
    for (schedule, repeats) in [
        (Schedule::At { at: anchor }, Repeats::Once),
        (hourly(Some(anchor)), Repeats::Every),
        (cron("30 7 * * *"), Repeats::Daily),
        (cron("30 7 * * 1-5"), Repeats::Weekly),
        (cron("*/10 * * * *"), Repeats::Cron),
    ] {
        let timing = Timing::of(&schedule, &zone);
        assert_eq!(timing.repeats, repeats);
        // Neither the seconds nor the anchor, which no field shows, move.
        let kept = timing.revised(&schedule, &zone).unwrap().unwrap();
        assert_eq!(kept, schedule);
    }
    let every = Schedule::Every {
        seconds: 5_400,
        anchor: Some(anchor),
    };
    let mut timing = Timing::of(&every, &zone);
    assert_eq!(
        (timing.every.as_str(), timing.unit),
        ("90", IntervalUnit::Minutes)
    );
    timing.every = "91".to_owned();
    assert_eq!(
        timing.revised(&every, &zone).unwrap().unwrap(),
        Schedule::Every {
            seconds: 5_460,
            anchor: None
        }
    );
    let weekly = Timing::of(&cron("30 7 * * 1-5"), &zone);
    assert_eq!(
        (
            weekly.clock.as_str(),
            weekly.days.as_slice(),
            weekly.zone.as_str()
        ),
        ("07:30", &[1, 2, 3, 4, 5][..], "Europe/Paris")
    );
}

#[test]
fn only_enabled_extensions_offer_their_checks() {
    let (on, off) = (spec(vec![]), spec(vec![]));
    let plugins = [plugin(true, &on), plugin(false, &off)];
    let sends = send_choices(&plugins);
    let checks: Vec<_> = sends
        .iter()
        .filter(|(sends, _)| matches!(sends, Sends::Trigger { .. }))
        .collect();
    let [(Sends::Trigger { extension, spec }, label)] = checks[..] else {
        panic!("{sends:?}");
    };
    assert_eq!((extension, spec), (&plugins[0].id, &on));
    assert!(label.contains(&plugins[0].name) && label.contains(&on.name));
    // Every choice has its own key, so the field can tell them apart.
    let keys: BTreeSet<_> = sends.iter().map(|(sends, _)| sends.key()).collect();
    assert_eq!(keys.len(), sends.len());
    // A trigger that uses one no longer offered still shows it.
    let used = Fires::Check {
        extension: plugins[1].id.clone(),
        spec: off,
    };
    assert_eq!(fire_choices(&plugins, &Fires::Clock).len(), 4);
    let choices = fire_choices(&plugins, &used);
    let (last, label) = choices.last().unwrap();
    assert_eq!(last, &used);
    assert!(label.contains(&plugins[1].name) && label.contains("not available"));
}

#[test]
fn an_extension_check_is_named_by_its_extension() {
    let check = spec(vec![]);
    let plugins = [plugin(true, &check)];
    let source = TriggerSource::ExtensionCheck {
        schedule: hourly(None),
        extension: plugins[0].id.clone(),
        check: check.name.clone(),
        args: Args::new(),
    };
    let said = describe_source(&source, &plugins, &TimeZone::UTC);
    assert!(said.contains(&plugins[0].name) && said.contains(&check.name));
    let said = describe_source(&source, &[], &TimeZone::UTC);
    assert!(said.contains(&plugins[0].id), "{said}");
}

#[test]
fn fields_become_arguments_of_their_declared_kinds() {
    let (text, number, flag, ratio, optional) = (
        param(ParamKind::String, true),
        param(ParamKind::Integer, false),
        param(ParamKind::Boolean, false),
        param(ParamKind::Number, false),
        param(ParamKind::String, false),
    );
    let params = [&text, &number, &flag, &ratio, &optional].map(Clone::clone);
    let value = unique("value");
    let count = arbitrary(1_000_000) as i64;
    let mut inputs: BTreeMap<_, _> = [
        (text.name.clone(), format!(" {value} ")),
        (number.name.clone(), format!(" {count} ")),
        (flag.name.clone(), "true".to_owned()),
        (ratio.name.clone(), "0.5".to_owned()),
        (optional.name.clone(), "  ".to_owned()),
    ]
    .into();
    let args = check_args(&params, &inputs).unwrap();
    // A string keeps its spaces; a parsed value does not need them gone.
    assert_eq!(args[&text.name], Value::Str(format!(" {value} ")));
    assert_eq!(args[&number.name], Value::Int(count));
    assert_eq!(args[&flag.name], Value::Bool(true));
    assert_eq!(args[&ratio.name], Value::Float(0.5));
    assert!(!args.contains_key(&optional.name), "{args:?}");

    inputs.insert(number.name.clone(), "many".into());
    assert_eq!(
        check_args(&params, &inputs),
        Err(ArgInputError::Kind {
            name: number.name.clone(),
            kind: ParamKind::Integer
        })
    );
    inputs.remove(&text.name);
    assert_eq!(
        check_args(&params, &inputs),
        Err(ArgInputError::Missing(text.name.clone()))
    );
    let list = param(ParamKind::Array, false);
    let listed = [(list.name.clone(), "[1]".to_owned())].into();
    assert_eq!(
        check_args(std::slice::from_ref(&list), &listed),
        Err(ArgInputError::Structured(list.name))
    );
}

#[test]
fn a_reply_can_go_to_each_destination_and_to_a_withdrawn_one() {
    let offered = [unique("hook"), unique("bot")];
    let gone = unique("gone");
    let choices = post_choices(&offered, Some(&offered[0]));
    assert_eq!(choices.len(), 3, "{choices:?}");
    assert_eq!(choices[0].0, None);
    assert_eq!(choices[2].0.as_ref(), Some(&offered[1]));
    let choices = post_choices(&offered, Some(&gone));
    let (to, label) = choices.last().unwrap();
    assert_eq!((choices.len(), to.as_ref()), (4, Some(&gone)));
    assert!(label.contains("no longer configured"), "{label}");
}

#[test]
fn a_spent_one_time_trigger_ran_out() {
    let at = 1_000 + arbitrary(1_000_000);
    let made = answers().draft(Some(&Ok(Schedule::At { at }))).unwrap();
    let mut once = trigger(made);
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
    once.source = TriggerSource::Clock {
        schedule: hourly(None),
    };
    assert!(!ran_out(&once));
}

#[test]
fn triggers_are_listed_soonest_first_and_paused_ones_last() {
    let with = |source: Option<TriggerSource>, enabled: bool, next: Option<u64>| {
        let mut made = trigger(answers().draft(Some(&Ok(hourly(None)))).unwrap());
        made.source = source.unwrap_or(made.source);
        (made.enabled, made.next) = (enabled, next);
        made
    };
    let change = || TriggerSource::TicketEvent {
        on: [TicketChangeKind::Closed].into(),
        filter: TicketFilter::default(),
    };
    let soon = arbitrary(1_000_000);
    let triggers = [
        with(None, false, None),
        with(Some(change()), true, None),
        with(None, true, Some(soon + 1)),
        with(None, true, Some(soon)),
        with(Some(change()), false, None),
    ];
    let order: Vec<_> = in_turn(&triggers).into_iter().map(Waits::trigger).collect();
    assert_eq!(
        order,
        [
            Waits::Time,
            Waits::Time,
            Waits::Change,
            Waits::Nothing,
            Waits::Nothing
        ]
    );
    assert_eq!(in_turn(&triggers)[0].id, triggers[3].id);
}

#[test]
fn a_conversation_chosen_for_another_agent_is_no_choice() {
    let (mine, theirs) = (Uuid::new_v4(), Uuid::new_v4());
    let offered = [(mine, unique("title"))];
    assert_eq!(still_offered(Some(mine), &offered), Some(mine));
    assert_eq!(still_offered(Some(theirs), &offered), None);
    assert_eq!(still_offered(None, &offered), None);
}

#[test]
fn the_trigger_form_builds_exactly_the_draft_it_shows() {
    let schedule = hourly(None);
    let mut asked = answers();
    asked.template.priority = TicketPriority::High;
    asked.coalesce = false;
    let made = asked.draft(Some(&Ok(schedule.clone()))).unwrap();
    assert_eq!(
        made.source,
        TriggerSource::Clock {
            schedule: schedule.clone()
        }
    );
    let TriggerAction::OpenTicket { template, coalesce } = made.action else {
        panic!("not a ticket");
    };
    assert_eq!((template, coalesce), (asked.template, false));
    // What is missing is said, all of it.
    let blank = Answers::default().gaps(None);
    assert_eq!(
        blank,
        [
            Incomplete::Name,
            Incomplete::Target,
            Incomplete::Unscheduled,
            Incomplete::Title
        ]
    );
    let missing = |change: &dyn Fn(&mut Answers)| {
        let mut answers = answers();
        change(&mut answers);
        answers.draft(Some(&Ok(schedule.clone()))).unwrap_err()
    };
    assert_eq!(missing(&|a| a.name = " ".into()), Incomplete::Name);
    assert_eq!(missing(&|a| a.agent = None), Incomplete::Target);
    assert_eq!(missing(&|a| a.template.title.clear()), Incomplete::Title);
    assert_eq!(answers().draft(None), Err(Incomplete::Unscheduled));
    let change = |a: &mut Answers| a.fires = Fires::TicketChange;
    assert_eq!(
        missing(&|a| {
            change(a);
            a.changes.clear();
        }),
        Incomplete::Changes
    );
    // A ticket change needs no schedule.
    let mut changes = answers();
    change(&mut changes);
    assert!(matches!(
        changes.draft(None).unwrap().source,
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
        missing(&|a| a.does = Does::Message),
        Incomplete::Conversation
    );
    let mut heartbeat = answers();
    message(&mut heartbeat);
    heartbeat.fires = Fires::Heartbeat;
    let made = heartbeat.draft(Some(&Ok(schedule.clone()))).unwrap();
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
fn editing_a_trigger_keeps_everything_the_form_does_not_show() {
    let zone = TimeZone::UTC;
    let schedule = hourly(Some(arbitrary(4_000_000_000)));
    let (url, most, table) = (
        param(ParamKind::String, true),
        param(ParamKind::Number, false),
        param(ParamKind::Object, true),
    );
    let check = spec(vec![url.clone(), most.clone(), table.clone()]);
    let plugins = [plugin(true, &check)];
    let args: Args = [
        (url.name, Value::Str(unique("url"))),
        // A number may be given as an integer, and is another as a fraction.
        (most.name.clone(), Value::Int(5)),
        (
            table.name,
            Value::Map([(unique("key"), Value::Int(1))].into()),
        ),
    ]
    .into();
    let mut ticket = answers();
    ticket.template.kind = TicketKind::Goal;
    ticket.template.acceptance = vec![unique("criterion")];
    ticket.template.parent = Some(Uuid::new_v4());
    let mut message = answers();
    message.does = Does::Message;
    message.conversation = Some(Uuid::new_v4());
    message.text = unique("text");
    message.deliver_to = Some(unique("hook"));
    for (source, answers) in [
        (
            TriggerSource::ExtensionCheck {
                schedule: schedule.clone(),
                extension: plugins[0].id.clone(),
                check: check.name.clone(),
                args,
            },
            &ticket,
        ),
        (
            TriggerSource::TicketEvent {
                on: [TicketChangeKind::StatusChanged(TicketStatus::Review)].into(),
                filter: TicketFilter {
                    link: Some(unique("link")),
                    ..Default::default()
                },
            },
            &message,
        ),
        (TriggerSource::Heartbeat { schedule }, &message),
    ] {
        let mut draft = answers.draft(Some(&Ok(hourly(None)))).unwrap();
        draft.source = source;
        let was = trigger(draft.clone());
        // Whether or not the extension is there now.
        for plugins in [&plugins[..], &[]] {
            let schedule = was
                .source
                .schedule()
                .and_then(|was| Timing::of(was, &zone).revised(was, &zone));
            assert_eq!(
                Answers::of(&was, plugins).draft(schedule.as_ref()),
                Ok(draft.clone())
            );
        }
        // What was typed over an argument counts, and only for its check.
        let mut answers = Answers::of(&was, &plugins);
        let said = Fires::Check {
            extension: plugins[0].id.clone(),
            spec: check.clone(),
        };
        if answers.fires == said {
            answers.inputs.insert(most.name.clone(), "6".to_owned());
            let args = answers.arguments(&check).unwrap();
            assert_eq!(args.get(&most.name), Some(&Value::Float(6.0)));
            answers.fire_on(said);
            assert!(answers.arguments(&check).is_err(), "all must be given anew");
        }
    }
}
