//! Running, Activity, Projects and the work board.
use super::{Driver, open, words};
use crate::places::Place;
use crate::sample::Sample;
use a206_core::tickets::{
    MAX_PAGE, Party, StatusChange, TicketChange, TicketEdit, TicketQuery, TicketStatus, Verdict,
    WaitingOn,
};
use a206_core::{Capability, Command, GoalStatus, Id, Reply, RunState, WorkAssignee, WorkStatus};
use gpui_kit::{Modifiers, MouseButton, TestAppContext, point, px};
use std::cell::Cell;
use std::rc::Rc;

impl Driver<'_> {
    /// Drag the card marked `card` onto the lane marked `lane`.
    fn drag(&mut self, card: &'static str, lane: &'static str) {
        let middle = |driver: &mut Self, label: &'static str| {
            driver
                .cx
                .debug_bounds(label)
                .unwrap_or_else(|| panic!("{label:?} is not on the page"))
                .center()
        };
        let (from, to) = (middle(self, card), middle(self, lane));
        let (left, none) = (MouseButton::Left, Modifiers::none());
        self.cx.simulate_mouse_down(from, left, none);
        self.cx
            .simulate_mouse_move(from + point(px(12.), px(4.)), left, none);
        self.draw();
        self.cx.simulate_mouse_move(to, left, none);
        self.draw();
        self.cx.simulate_mouse_up(to, left, none);
        self.draw();
        let carried = self.cx.update(|_, cx| cx.has_active_drag());
        assert!(!carried, "{card} is let go");
    }
}

/// The one change to a ticket sent since the last call.
fn ticket_change(driver: &mut Driver) -> TicketChange {
    match driver.sent_once() {
        Command::ChangeTicket {
            expected_revision,
            change,
            ..
        } => {
            let comment = matches!(change, TicketChange::Comment(_));
            assert_eq!(expected_revision.is_none(), comment, "{change:?}");
            change
        }
        other => panic!("{other:?}"),
    }
}

#[gpui_kit::test]
fn a_run_is_paused_resumed_and_stopped_from_its_row(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    let approving = sample.approving;
    sample.snapshot.threads.retain(|t| t.id == approving);
    let mut driver = open(sample, Place::Running, cx);
    driver.click("Pause");
    assert_eq!(driver.sent(), [Command::PauseRun { thread: approving }]);
    driver.click("Stop");
    assert_eq!(driver.sent(), [Command::CancelRun { thread: approving }]);
    driver.snapshot(|snapshot| snapshot.threads[0].paused = true);
    assert!(!driver.shows("Pause"));
    driver.click("Resume");
    assert_eq!(driver.sent(), [Command::ResumeRun { thread: approving }]);
    let place = driver.workspace.read_with(driver.cx, |w, _| w.place);
    assert_eq!(place, Place::Running, "the buttons do not open the row");
    driver.snapshot(|snapshot| snapshot.threads[0].state = RunState::Cancelling);
    assert!(!driver.shows("Stop"), "it is stopping already");
}

#[gpui_kit::test]
fn what_a_page_names_opens_from_it(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    // One card, so one of each button.
    sample.snapshot.projects.remove(0);
    let project = sample.snapshot.projects[0].clone();
    let mut driver = open(sample, Place::Projects, cx);
    let place = |driver: &mut Driver| driver.workspace.read_with(driver.cx, |w, _| w.place);
    driver.click("Work board");
    assert_eq!(place(&mut driver), Place::Work(Some(project.id)));
    driver.go(Place::Projects);
    driver.click("Coordinator");
    assert_eq!(place(&mut driver), Place::Chat(Some(project.manager)));
    driver.click("conversation:Plan the release");
    let Place::Chat(Some(opened)) = place(&mut driver) else {
        panic!("no conversation opened");
    };
    assert_ne!(opened, project.manager);
}

#[gpui_kit::test]
fn activity_reads_older_events_until_the_first(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), Place::Activity, cx);
    let bounds = driver.cx.debug_bounds("Show older").unwrap();
    // Below the newest hundred rows, so it is scrolled to first.
    let middle = driver.cx.update(|window, _| {
        let size = window.viewport_size();
        point(size.width / 2., size.height / 2.)
    });
    driver.cx.simulate_event(gpui_kit::ScrollEvent {
        position: middle,
        delta: gpui_kit::ScrollDelta::Pixels(point(px(0.), -bounds.bottom())),
        ..Default::default()
    });
    driver.draw();
    driver.click("Show older");
    assert!(!driver.shows("Show older"), "that was all of it");
}

#[gpui_kit::test]
fn a_new_project_takes_its_folders_name_until_it_is_given_another(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), Place::Projects, cx);
    driver.click("New project");
    driver.paste("~/work/garden");
    driver.press("enter");
    let created = |name: &str, root: &str| Command::CreateProject {
        name: name.to_owned(),
        root: root.into(),
        create: true,
    };
    assert_eq!(driver.sent_once(), created("garden", "~/work/garden"));
    // Refused, with no gateway behind the sample: the form stays to say so.
    assert!(driver.shows("Create project"));
    let name = words();
    driver.click("Name");
    driver.press("secondary-a");
    driver.paste(&name);
    driver.click("Choose…");
    driver.click("Home");
    driver.click("folder:src");
    driver.click("folder:agent-206");
    driver.click("Use this folder");
    driver.click("Create project");
    let root = "/home/me/src/agent-206";
    assert_eq!(driver.sent_once(), created(&name, root));
}

#[gpui_kit::test]
fn a_ticket_moves_between_lanes_that_take_it(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), Place::Work(None), cx);
    driver.drag("ticket:A206-6", "lane:Backlog");
    assert_eq!(
        ticket_change(&mut driver),
        TicketChange::Status(StatusChange::Backlog)
    );
    driver.drag("ticket:A206-6", "lane:Waiting");
    assert_eq!(
        ticket_change(&mut driver),
        TicketChange::Status(StatusChange::Wait(WaitingOn::User))
    );
    driver.drag("ticket:A206-6", "lane:In review");
    assert_eq!(ticket_change(&mut driver), TicketChange::Submit);
    // Only the gateway starts work.
    driver.drag("ticket:A206-6", "lane:Active");
    assert_eq!(driver.sent(), []);
    driver.click("By holder");
    driver.drag("ticket:A206-6", "lane:Rae");
    let rae = Party::Agent("rae".to_owned());
    assert_eq!(
        ticket_change(&mut driver),
        TicketChange::Assign { to: rae.clone() }
    );
    // One that is being worked goes with a note, and only to an agent.
    driver.drag("ticket:A206-4", "lane:You");
    assert_eq!(driver.sent(), []);
    driver.drag("ticket:A206-4", "lane:Ivo");
    assert_eq!(driver.sent(), []);
    let note = words();
    driver.paste(&note);
    driver.click("Hand off");
    let to = Party::Agent("ivo".to_owned());
    assert_eq!(
        ticket_change(&mut driver),
        TicketChange::HandOff { to, note }
    );
}

#[gpui_kit::test]
fn a_ticket_is_reviewed_in_its_dialog(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), Place::Work(None), cx);
    driver.click("ticket:A206-7");
    // A criterion is unchecked.
    driver.click("Approve");
    assert_eq!(driver.sent(), []);
    driver.click("Check");
    let evidence = words();
    driver.paste(&evidence);
    // Enter writes a line; it does not send what is written so far.
    driver.press("enter");
    assert_eq!(driver.sent(), []);
    driver.paste("and again");
    driver.click("Check");
    let evidence = format!("{evidence}\nand again");
    assert_eq!(
        ticket_change(&mut driver),
        TicketChange::Check {
            criterion: 2,
            evidence
        }
    );
    driver.press("escape");
    driver.click("Request changes");
    let why = words();
    driver.paste(&why);
    driver.click("Request changes");
    assert_eq!(
        ticket_change(&mut driver),
        TicketChange::Review(Verdict::RequestChanges(why))
    );
}

#[gpui_kit::test]
fn a_ticket_that_asks_the_user_is_answered_and_handed_back(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), Place::Work(None), cx);
    driver.click("ticket:A206-5");
    driver.click("Your answer");
    let answer = words();
    driver.paste(&answer);
    driver.click("Answer and hand back");
    let asked = driver.sent();
    assert!(
        matches!(&asked[..], [Command::ChangeTicket { change: TicketChange::Comment(said), .. }]
            if *said == answer),
        "the answer goes first, and nothing follows one that was refused: {asked:?}"
    );
}

#[gpui_kit::test]
fn a_new_ticket_says_what_done_means(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let project = sample.snapshot.projects[0].id;
    let mut driver = open(sample, Place::Work(None), cx);
    driver.click("New ticket");
    let title = words();
    driver.paste(&title);
    driver.click("Acceptance criteria");
    driver.paste("It builds\n\n  It is documented");
    driver.click("Priority");
    driver.click("menu:Urgent");
    driver.click("Open ticket");
    let Command::OpenTicket { draft } = driver.sent_once() else {
        panic!("not a new ticket");
    };
    assert_eq!((draft.project, draft.title), (project, title));
    assert_eq!(draft.acceptance, ["It builds", "It is documented"]);
    assert_eq!(draft.priority, a206_core::tickets::TicketPriority::Urgent);
    // The project's default agent.
    assert_eq!(draft.owner, Party::Agent("rae".to_owned()));
    assert!(!draft.backlog);
}

#[gpui_kit::test]
fn editing_a_ticket_keeps_what_it_does_not_show_as_changed(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), Place::Work(None), cx);
    driver.click("ticket:A206-7");
    driver.click("Edit");
    driver.press("secondary-a");
    let title = words();
    driver.paste(&title);
    driver.click("Save");
    let TicketChange::Edit(TicketEdit {
        title: sent,
        brief,
        links,
        ..
    }) = ticket_change(&mut driver)
    else {
        panic!("not an edit");
    };
    assert_eq!(sent, title);
    assert!(brief.contains("One lane per **status**"));
    assert_eq!(links.len(), 1);
}

#[gpui_kit::test]
fn a_ticket_stops_waiting_for_one_that_closed(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    let (answers, project) = (sample.answers.clone(), sample.snapshot.projects[0].id);
    let query = TicketQuery {
        project,
        limit: MAX_PAGE,
        ..TicketQuery::default()
    };
    let Some(Reply::Tickets(page)) = answers(&Command::Tickets { query }) else {
        panic!("no tickets");
    };
    let id = |key: &str| page.tickets.iter().find(|t| t.key == key).unwrap().id;
    let (edited, closed) = (id("A206-7"), Id::new_v4());
    // The ticket waits for one that is not among the project's open ones.
    sample.answers = Rc::new(move |command| {
        let asked = match command {
            Command::Ticket { id } if *id == closed => Command::Ticket { id: edited },
            other => other.clone(),
        };
        let mut reply = answers(&asked)?;
        if let (Command::Ticket { id }, Reply::Ticket(view)) = (command, &mut reply) {
            if *id == closed {
                view.ticket.id = closed;
                view.ticket.key = "A206-1".to_owned();
                view.ticket.title = "Pick a toolkit".to_owned();
                view.ticket.status = TicketStatus::Done;
            } else if *id == edited {
                view.ticket.depends_on = [closed].into();
                view.ticket.brief = "    indented\n".to_owned();
            }
        }
        Some(reply)
    });
    let mut driver = open(sample, Place::Work(None), cx);
    driver.click("ticket:A206-7");
    driver.click("Edit");
    driver.click("Waits for");
    driver.click("menu:A206-1 · Pick a toolkit (done)");
    driver.click("Save");
    let TicketChange::Edit(edit) = ticket_change(&mut driver) else {
        panic!("not an edit");
    };
    assert!(edit.depends_on.is_empty());
    assert_eq!(edit.brief, "    indented\n", "nobody changed it");
}

#[gpui_kit::test]
fn a_work_item_goes_to_a_profile_saved_since_the_page_opened(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    let description = format!("{}\n", words());
    sample.snapshot.work_items.truncate(1);
    sample.snapshot.work_items[0].description = description.clone();
    let title = sample.snapshot.work_items[0].title.clone();
    let (answers, name) = (sample.answers.clone(), words());
    let saved = Rc::new(Cell::new(false));
    let (added, given) = (saved.clone(), name.clone());
    sample.answers = Rc::new(move |command| {
        let mut reply = answers(command)?;
        if let (true, Reply::AgentProfiles(profiles)) = (added.get(), &mut reply) {
            let mut profile = profiles.profiles[0].clone();
            profile.id = given.clone();
            profile.name = given.clone();
            profiles.profiles.push(profile);
        }
        Some(reply)
    });
    let mut driver = open(sample, Place::Work(None), cx);
    driver.click("Goals & work items");
    // No journal event tells of it.
    saved.set(true);
    let card: &'static str = Box::leak(format!("item:{title}").into_boxed_str());
    driver.click(card);
    driver.click("Assigned to");
    let profile: &'static str = Box::leak(format!("menu:{name}").into_boxed_str());
    driver.click(profile);
    driver.click("Save");
    let Command::SaveWorkItem { draft, .. } = driver.sent_once() else {
        panic!("not a work item");
    };
    assert_eq!(draft.assignee, Some(WorkAssignee::Profile(name)));
    assert_eq!(draft.description, description, "nobody changed it");
}

#[gpui_kit::test]
fn a_capability_the_coordinator_lost_can_be_taken_off_and_put_back(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    sample.snapshot.work_items.truncate(1);
    let item = &mut sample.snapshot.work_items[0];
    item.assignee = Some(WorkAssignee::Profile("reviewer".to_owned()));
    item.requested_capabilities = [Capability::GitRead].into();
    let title = item.title.clone();
    for thread in &mut sample.snapshot.threads {
        thread.grant.capabilities.clear();
    }
    let mut driver = open(sample, Place::Work(None), cx);
    driver.click("Goals & work items");
    let card: &'static str = Box::leak(format!("item:{title}").into_boxed_str());
    driver.click(card);
    let read: &'static str =
        Box::leak(format!("menu:{}", Capability::GitRead.label()).into_boxed_str());
    for left in [false, true] {
        driver.click("Allowed to");
        driver.click(read);
        driver.click("Save");
        let Command::SaveWorkItem { draft, .. } = driver.sent_once() else {
            panic!("not a work item");
        };
        let asked = draft.requested_capabilities.contains(&Capability::GitRead);
        assert_eq!(asked, left);
    }
}

#[gpui_kit::test]
fn a_work_item_is_started_blocked_and_moved(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let todo = sample
        .snapshot
        .work_items
        .iter()
        .find(|item| item.status == WorkStatus::Todo)
        .unwrap()
        .clone();
    let blocked = sample
        .snapshot
        .work_items
        .iter()
        .find(|item| item.status == WorkStatus::Blocked)
        .unwrap()
        .clone();
    let mut sample = sample;
    // One Start button on the board.
    let kept = [todo.id, blocked.id];
    sample.snapshot.work_items.retain(|i| kept.contains(&i.id));
    let done = sample
        .snapshot
        .work_items
        .iter_mut()
        .find(|item| item.id == blocked.id)
        .unwrap();
    done.assignee = None;
    let mut driver = open(sample, Place::Work(None), cx);
    driver.click("Goals & work items");
    driver.click("Start");
    assert_eq!(driver.sent_once(), Command::StartWorkItem { item: todo.id });
    let card: &'static str = Box::leak(format!("item:{}", todo.title).into_boxed_str());
    driver.drag(card, "lane:Blocked");
    assert_eq!(driver.sent(), [], "it asks what blocks it first");
    let reason = words();
    driver.paste(&reason);
    driver.click("Block");
    let Command::SaveWorkItem {
        draft,
        expected_revision,
    } = driver.sent_once()
    else {
        panic!("not a work item");
    };
    assert_eq!(draft.status, WorkStatus::Blocked);
    assert_eq!(draft.blocked_reason, Some(reason));
    assert_eq!(expected_revision, Some(todo.revision));
    driver.press("escape");
    let card: &'static str = Box::leak(format!("item:{}", blocked.title).into_boxed_str());
    driver.drag(card, "lane:Done");
    let Command::SaveWorkItem { draft, .. } = driver.sent_once() else {
        panic!("not a work item");
    };
    assert_eq!(draft.id, Some(blocked.id));
    assert_eq!(draft.status, WorkStatus::Done);
    assert_eq!(draft.blocked_reason, None, "nothing blocks it now");
}

#[gpui_kit::test]
fn a_goal_is_added_and_achieved(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    sample.snapshot.goals.truncate(1);
    let goal = sample.snapshot.goals[0].clone();
    let mut driver = open(sample, Place::Work(None), cx);
    driver.click("Goals & work items");
    driver.click("Goal status");
    driver.click("menu:Achieved");
    let Command::SaveGoal {
        draft,
        expected_revision,
    } = driver.sent_once()
    else {
        panic!("not a goal");
    };
    assert_eq!((draft.id, draft.outcome), (Some(goal.id), goal.outcome));
    assert_eq!(draft.status, GoalStatus::Achieved);
    assert_eq!(expected_revision, Some(goal.revision));
    driver.click("New goal");
    let (title, outcome) = (words(), words());
    driver.paste(&title);
    // A goal needs its outcome.
    driver.press("enter");
    assert_eq!(driver.sent(), []);
    driver.click("Outcome");
    driver.paste(&outcome);
    driver.click("Add goal");
    let Command::SaveGoal {
        draft,
        expected_revision: None,
    } = driver.sent_once()
    else {
        panic!("not a new goal");
    };
    assert_eq!((draft.title, draft.outcome), (title, outcome));
    assert_eq!((draft.id, draft.status), (None, GoalStatus::Active));
}

#[gpui_kit::test]
fn a_ticket_for_the_user_waits_in_the_inbox(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let [ticket, ..] = &sample.snapshot.user_tickets[..] else {
        panic!("the sample has a ticket for the user");
    };
    let row: &'static str = format!("ticket:{}", ticket.key).leak();
    let mut driver = open(sample, Place::Inbox, cx);
    driver.click(row);
    driver.settle();
    assert!(
        driver.shows("Comment") || driver.shows("Your answer"),
        "it opened"
    );
    driver.press("escape");
    driver.settle();
    // Someone settled it meanwhile.
    driver.snapshot(|snapshot| snapshot.user_tickets.clear());
    assert!(!driver.shows(row));
}

#[gpui_kit::test]
fn the_board_shows_one_holders_tickets_or_a_managers_teams(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), Place::Work(None), cx);
    let (mine, theirs) = ("ticket:A206-7", "ticket:A206-4");
    assert!(driver.shows(mine) && driver.shows(theirs));
    driver.click("Held by");
    driver.click("menu:Noor’s team");
    assert!(!driver.shows(mine), "the user is on nobody's team");
    assert!(driver.shows(theirs));
    driver.click("By holder");
    assert!(driver.shows("lane:Ivo") && driver.shows("lane:Rae"));
    assert!(!driver.shows("lane:You"));
    driver.click("Held by");
    driver.click("menu:You");
    assert!(driver.shows(mine) && !driver.shows("lane:Rae"));
}
