//! The Schedules page: triggers and scheduled messages, and the forms that
//! make them.
use super::{Driver, open, words};
use crate::places::Place;
use crate::sample::Sample;
use a206_core::extension::Value;
use a206_core::tickets::{Party, TicketKind, TicketStatus};
use a206_core::triggers::{TicketChangeKind, Trigger, TriggerAction, TriggerDraft, TriggerSource};
use a206_core::{Command, Id, JobKind, Reply, Schedule, app};
use gpui_kit::TestAppContext;
use std::collections::BTreeSet;

/// The sample's triggers, as its gateway tells them.
fn triggers(sample: &Sample) -> Vec<Trigger> {
    let every = Command::Triggers {
        project: None,
        after: None,
    };
    match (sample.answers)(&every) {
        Some(Reply::Triggers(page)) => page.triggers,
        other => panic!("{other:?}"),
    }
}

/// The conversation of the sample with the title `title`.
fn conversation(sample: &Sample, title: &str) -> Id {
    let mut threads = sample.snapshot.threads.iter();
    threads.find(|thread| thread.title == title).unwrap().id
}

impl Driver<'_> {
    /// The one trigger added since the last call.
    fn added(&mut self) -> TriggerDraft {
        match self.sent_once() {
            Command::AddTrigger { draft } => draft,
            other => panic!("{other:?}"),
        }
    }

    /// Open the form for a new trigger of the sample's first project, and
    /// name it.
    fn new_trigger(&mut self) -> String {
        self.click("New");
        self.click("menu:Trigger for an agent");
        let name = words();
        self.paste(&name);
        self.click("Project");
        self.click("menu:agent-206");
        name
    }
}

#[gpui_kit::test]
fn a_trigger_opens_a_ticket_on_the_days_chosen(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let project = sample.snapshot.projects[0].id;
    let mut driver = open(sample, Place::Schedules, cx);
    let name = driver.new_trigger();
    driver.click("Weekly");
    driver.click("Tuesday");
    driver.click("Add trigger");
    assert_eq!(driver.sent(), [], "the ticket has no title");
    let title = words();
    driver.click("Ticket title");
    driver.paste(&title);
    driver.click("Acceptance criteria");
    driver.paste("Builds\n\nTests pass");
    driver.click("Kind");
    driver.click("menu:Goal");
    driver.click("Add trigger");
    let draft = driver.added();
    assert_eq!((draft.name, draft.project), (name, project));
    assert_eq!(draft.agent, "rae", "the project's default agent");
    let Some(Schedule::Cron { expression, .. }) = draft.source.schedule() else {
        panic!("{:?}", draft.source);
    };
    assert_eq!(expression, "0 9 * * 1,3,4,5");
    let TriggerAction::OpenTicket { template, coalesce } = draft.action else {
        panic!("it opens no ticket");
    };
    assert_eq!((template.title, coalesce), (title, true));
    assert_eq!(template.acceptance, ["Builds", "Tests pass"]);
    assert_eq!(template.kind, TicketKind::Goal);
}

#[gpui_kit::test]
fn a_trigger_messages_its_agent_when_a_ticket_changes(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let talk = conversation(&sample, "Draft the changelog");
    let mut driver = open(sample, Place::Schedules, cx);
    driver.new_trigger();
    driver.click("Starts");
    driver.click("menu:When a ticket changes");
    driver.click("changes: Opened");
    driver.click("Message one of its conversations");
    let text = words();
    driver.click("Message");
    driver.paste(&text);
    driver.click("Add trigger");
    assert_eq!(driver.sent(), [], "no change sets it off");
    driver.click("changes: Moved to Waiting");
    driver.click("Only assigned to");
    driver.click("menu:Rae");
    driver.click("Post replies to");
    driver.click("menu:releases");
    driver.click("Add trigger");
    let draft = driver.added();
    let TriggerSource::TicketEvent { on, filter } = draft.source else {
        panic!("{:?}", draft.source);
    };
    let waiting = TicketChangeKind::StatusChanged(TicketStatus::Waiting);
    assert_eq!(on, BTreeSet::from([waiting]));
    assert_eq!(filter.assignee, Some(Party::Agent("rae".to_owned())));
    let deliver_to = Some("releases".to_owned());
    let expected = TriggerAction::SendMessage {
        conversation: talk,
        text,
        deliver_to,
    };
    assert_eq!(draft.action, expected, "its one conversation is chosen");
}

#[gpui_kit::test]
fn a_check_is_asked_with_the_values_written(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), Place::Schedules, cx);
    driver.new_trigger();
    driver.click("Ticket title");
    driver.paste(&words());
    driver.click("Starts");
    driver.click("menu:On a schedule, when Feeds “new_items” fires");
    driver.click("Add trigger");
    assert_eq!(driver.sent(), [], "the feed has no address");
    let address = words();
    driver.click("address");
    driver.paste(&address);
    driver.click("most");
    driver.paste(&words());
    driver.click("Add trigger");
    assert_eq!(driver.sent(), [], "words are no number");
    driver.press("secondary-a");
    driver.paste("7");
    driver.click("full_text");
    driver.click("menu:Yes");
    driver.click("Add trigger");
    let TriggerSource::ExtensionCheck { args, .. } = driver.added().source else {
        panic!("no check sets it off");
    };
    let args: Vec<_> = args.into_iter().collect();
    let expected = [
        ("address", Value::Str(address)),
        ("full_text", Value::Bool(true)),
        ("most", Value::Int(7)),
    ]
    .map(|(name, value)| (name.to_owned(), value));
    assert_eq!(args, expected);
}

#[gpui_kit::test]
fn what_nobody_changed_in_a_trigger_stays(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let all = triggers(&sample);
    let mut driver = open(sample, Place::Schedules, cx);
    for trigger in all {
        driver.click(format!("schedule:{}", trigger.name).leak());
        driver.click("Edit");
        let name = words();
        driver.press("secondary-a");
        driver.paste(&name);
        driver.click("Save");
        let expected = Command::EditTrigger {
            id: trigger.id,
            expected_revision: trigger.revision,
            draft: TriggerDraft {
                name,
                project: trigger.project,
                agent: trigger.agent,
                source: trigger.source,
                action: trigger.action,
            },
        };
        assert_eq!(driver.sent_once(), expected, "{}", trigger.name);
        // The sample's gateway refuses it, so the form is still open.
        driver.press("escape");
        driver.settle();
        driver.press("escape");
        driver.settle();
    }
}

#[gpui_kit::test]
fn a_message_is_scheduled_from_its_conversation(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let thread = sample.finished;
    let place = Place::of(app::Place::Conversation, Some(&thread.to_string())).unwrap();
    let mut driver = open(sample, place, cx);
    driver.click("More");
    driver.click("menu:Schedule a message…");
    let (name, text) = (words(), words());
    driver.paste(&name);
    driver.click("Message");
    driver.paste(&text);
    driver.click("On an interval");
    driver.click("Every");
    driver.press("secondary-a");
    driver.paste("3");
    driver.click("Unit");
    driver.click("menu:Hours");
    driver.click("Schedule");
    let expected = Command::ScheduleJob {
        name,
        thread,
        text,
        schedule: Schedule::Every {
            seconds: 3 * 60 * 60,
            anchor: None,
        },
        kind: JobKind::Message,
    };
    assert_eq!(driver.sent_once(), expected);
}

#[gpui_kit::test]
fn a_schedule_is_run_paused_and_removed_from_its_row(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let nightly = triggers(&sample).remove(0);
    let paused = sample.snapshot.jobs[1].clone();
    assert!(!paused.enabled);
    let mut driver = open(sample, Place::Schedules, cx);
    let id = nightly.id;
    let menu: &'static str = format!("more:{}", nightly.name).leak();
    driver.click(menu);
    driver.click("menu:Run now");
    assert_eq!(driver.sent_once(), Command::FireTrigger { id });
    driver.click(menu);
    driver.click("menu:Pause");
    let enabled = false;
    assert_eq!(
        driver.sent_once(),
        Command::SetTriggerEnabled { id, enabled }
    );
    driver.click(menu);
    driver.click("menu:Remove…");
    assert_eq!(driver.sent(), [], "it asks first");
    driver.confirm();
    assert_eq!(driver.sent_once(), Command::RemoveTrigger { id });

    let id = paused.id;
    driver.click(format!("more:{}", paused.name).leak());
    driver.click("menu:Resume");
    let enabled = true;
    assert_eq!(driver.sent_once(), Command::SetJobEnabled { id, enabled });
}

#[gpui_kit::test]
fn a_scheduled_messages_replies_are_posted_where_the_user_says(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let job = sample.snapshot.jobs[0].clone();
    let mut driver = open(sample, Place::Schedules, cx);
    driver.click(format!("schedule:{}", job.name).leak());
    driver.click("Post replies to");
    driver.click("menu:releases");
    let to = Some("releases".to_owned());
    assert_eq!(
        driver.sent_once(),
        Command::SetJobDelivery { id: job.id, to }
    );
    driver.snapshot(|snapshot| snapshot.jobs.clear());
    assert!(!driver.shows("Post replies to"), "it was removed");
}

/// The schedule form's zone belongs to what repeats: looking at a one-time
/// schedule, which needs a named one, does not change it.
#[gpui_kit::test]
fn a_look_at_once_leaves_the_gateways_time_zone(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let heartbeat = triggers(&sample).remove(2);
    let schedule = heartbeat.source.schedule().unwrap().clone();
    assert!(matches!(schedule, Schedule::Cron { zone: None, .. }));
    let mut driver = open(sample, Place::Schedules, cx);
    driver.click(format!("schedule:{}", heartbeat.name).leak());
    driver.click("Edit");
    driver.click("Once");
    driver.click("Weekly");
    driver.click("Save");
    let Command::EditTrigger { draft, .. } = driver.sent_once() else {
        panic!("it was not edited");
    };
    assert_eq!(draft.source.schedule(), Some(&schedule));
}

/// GW-013: what a click chooses, the keyboard chooses too.
#[gpui_kit::test]
fn a_weekly_schedule_is_chosen_with_the_keyboard(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let mut driver = open(sample, Place::Schedules, cx);
    driver.new_trigger();
    driver.click("Ticket title");
    driver.paste(&words());
    // Its repeats start at Daily; Weekly is the next one.
    driver.click("Daily");
    driver.press("tab");
    driver.key("space");
    // The rest of the repeats, then the days.
    driver.press("tab tab");
    driver.key("space");
    driver.click("Add trigger");
    let schedule = driver.added().source.schedule().cloned();
    let Some(Schedule::Cron { expression, .. }) = schedule else {
        panic!("{schedule:?}");
    };
    assert_eq!(expression, "0 9 * * 2,3,4,5", "without Monday");
}

#[gpui_kit::test]
fn a_ticket_stays_part_of_one_only_in_its_own_project(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let nightly = triggers(&sample).remove(0);
    let parent = |action: &TriggerAction| match action {
        TriggerAction::OpenTicket { template, .. } => template.parent,
        TriggerAction::SendMessage { .. } => panic!("it opens no ticket"),
    };
    assert!(parent(&nightly.action).is_some());
    let website = sample.snapshot.projects[1].id;
    let mut driver = open(sample, Place::Schedules, cx);
    driver.snapshot(|snapshot| {
        let mut staffing = snapshot.staffing[0].clone();
        staffing.project = website;
        snapshot.staffing.push(staffing);
    });
    let edited = |driver: &mut Driver<'_>| {
        driver.click("Save");
        match driver.sent_once() {
            Command::EditTrigger { draft, .. } => draft,
            other => panic!("{other:?}"),
        }
    };
    driver.click(format!("schedule:{}", nightly.name).leak());
    driver.click("Edit");
    driver.click("Project");
    driver.click("menu:Website");
    let moved = edited(&mut driver);
    assert_eq!((moved.project, parent(&moved.action)), (website, None));
    driver.click("Project");
    driver.click("menu:agent-206");
    assert_eq!(edited(&mut driver).action, nightly.action, "as it was");
    driver.click("Part of");
    driver.click("menu:No ticket");
    driver.click("Project");
    driver.click("menu:agent-206");
    assert_eq!(parent(&edited(&mut driver).action), None, "it stays out");
}
