//! The Agents page: agents, where they work, helper profiles, teams and the
//! move from one to the other.
use super::{Driver, open, words};
use crate::places::Place;
use crate::sample::Sample;
use a206_core::{
    Agent, AgentDraft, Capability, Command, ErrorKind, ErrorReport, Function, Mode, Reply,
    Staffing, app,
};
use gpui_kit::TestAppContext;
use std::cell::Cell;
use std::rc::Rc;

/// The agent `id` as the sample's gateway tells it.
fn agent(sample: &Sample, id: &str) -> Agent {
    let answer = (sample.answers)(&Command::Agent { id: id.to_owned() });
    match answer {
        Some(Reply::Agent(agent)) => *agent,
        other => panic!("{other:?}"),
    }
}

fn staffing(sample: &Sample, agent: &str) -> Staffing {
    let mut all = sample.snapshot.staffing.iter();
    all.find(|staffing| staffing.agent == agent)
        .unwrap()
        .clone()
}

impl Driver<'_> {
    /// The one agent saved since the last call, and the version it edits.
    fn saved_agent(&mut self) -> (AgentDraft, Option<String>) {
        match self.sent_once() {
            Command::SaveAgent {
                draft,
                expected_digest,
            } => (draft, expected_digest),
            other => panic!("{other:?}"),
        }
    }
}

#[gpui_kit::test]
fn an_agent_is_edited_in_parts_and_saved_whole(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let rae = agent(&sample, "rae");
    let mut driver = open(sample, Place::Agents, cx);
    driver.click("agent:Rae");
    driver.click("Edit");
    let name = words();
    driver.press("secondary-a");
    driver.paste(&name);
    driver.click("Access");
    driver.click("everywhere: Use the browser");
    driver.click("Team & models");
    driver.click("Reviewed by");
    driver.click("menu:Ivo");
    driver.click("Save");
    let (draft, expected) = driver.saved_agent();
    assert_eq!(expected, Some(rae.digest));
    let mut same = rae.definition;
    assert!(same.everywhere.insert(Capability::Browser));
    same.reviewers.push("ivo".to_owned());
    same.name = name;
    assert_eq!(draft, same, "what was not touched stays");
}

#[gpui_kit::test]
fn a_new_agent_takes_its_id_from_its_name_until_another_is_written(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), Place::Agents, cx);
    driver.click("New");
    driver.click("menu:Agent");
    driver.click("Create agent");
    assert_eq!(driver.sent(), [], "it has no name");
    driver.click("Name");
    driver.paste("Release Notes");
    driver.click("Create agent");
    assert_eq!(driver.sent(), [], "it has no role");
    driver.click("Role");
    driver.paste("Writes the notes");
    driver.click("Function");
    driver.click("menu:Review");
    driver.click("Create agent");
    let (draft, expected) = driver.saved_agent();
    assert_eq!((draft.id.as_str(), expected), ("release-notes", None));
    assert_eq!(draft.function, Function::Review);
    assert!(draft.model.is_some(), "it starts on the default model");
    driver.click("ID");
    driver.press("secondary-a");
    driver.paste("notes");
    driver.click("Name");
    driver.paste(" again");
    driver.click("Create agent");
    let (draft, _) = driver.saved_agent();
    assert_eq!(draft.id, "notes");
}

#[gpui_kit::test]
fn an_agent_is_put_on_a_project_and_taken_off(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let here = staffing(&sample, "ivo");
    let site = sample.snapshot.projects[1].id;
    let mut driver = open(sample, Place::Agents, cx);
    driver.click("agent:Ivo");
    driver.click("Add to a project");
    driver.click("may: Run project commands");
    driver.click("Tokens a day");
    driver.paste("5000");
    driver.click("Add to project");
    let Command::SetStaffing { staffing, expected } = driver.sent_once() else {
        panic!("not put on a project");
    };
    assert_eq!((staffing.project, expected), (site, None));
    assert_eq!(staffing.daily_tokens, Some(5000));
    assert_eq!(
        staffing.capabilities.into_iter().collect::<Vec<_>>(),
        [Capability::Execute]
    );
    driver.press("escape");
    driver.settle();
    driver.click("staffing:agent-206");
    driver.click("menu:Make it the default agent");
    let lead = Staffing {
        default: true,
        ..here.clone()
    };
    assert_eq!(
        driver.sent_once(),
        Command::SetStaffing {
            staffing: lead,
            expected: Some(here.clone()),
        }
    );
    driver.click("staffing:agent-206");
    driver.click("menu:Take it off the project…");
    assert_eq!(driver.sent(), [], "it asks first");
    driver.confirm();
    assert_eq!(
        driver.sent_once(),
        Command::RemoveStaffing { expected: here }
    );
}

#[gpui_kit::test]
fn an_agent_is_talked_to_disabled_and_deleted(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (ivo, project) = (agent(&sample, "ivo"), sample.snapshot.projects[0].id);
    let mut driver = open(sample, Place::Agents, cx);
    driver.click("Start a chat");
    assert_eq!(
        driver.sent_once(),
        Command::StartAgentConversation {
            project,
            agent: "ivo".to_owned(),
            title: "Ivo".to_owned(),
        }
    );
    driver.click("More");
    driver.click("menu:Disable");
    let (draft, expected) = driver.saved_agent();
    assert!(draft.disabled);
    assert_eq!(expected.as_ref(), Some(&ivo.digest));
    driver.click("More");
    driver.click("menu:Delete…");
    assert_eq!(driver.sent(), [], "it asks first");
    driver.confirm();
    assert_eq!(
        driver.sent_once(),
        Command::DeleteAgent {
            id: "ivo".to_owned(),
            expected_digest: ivo.digest,
        }
    );
    // Disabled agents start nothing.
    driver.click("agent:Mara");
    assert!(!driver.shows("Start a chat"));
}

#[gpui_kit::test]
fn a_projects_soul_file_is_reviewed_before_it_is_saved(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let project = sample.snapshot.projects[0].id;
    let Some(Reply::PersonalityProposal(told)) =
        (sample.answers)(&Command::PersonalityProposal { project })
    else {
        panic!("no proposal");
    };
    let mut driver = open(sample, Place::Agents, cx);
    driver.click("agent:Rae");
    driver.click("staffing:agent-206");
    driver.click("menu:Take its personality from SOUL.md…");
    let read = Command::PersonalityProposal { project };
    assert_eq!(driver.sent_once(), read, "nothing is saved yet");
    driver.click("Save");
    let (draft, expected) = driver.saved_agent();
    assert_eq!(draft.personality, Some(told.personality));
    assert_eq!(draft.role, told.agent.definition.role);
    assert_eq!(expected, Some(told.agent.digest));
}

#[gpui_kit::test]
fn a_helper_profile_can_be_held_to_less(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), Place::Agents, cx);
    driver.click("New");
    driver.click("menu:Helper profile");
    driver.paste("Fact finder");
    driver.click("Mode");
    driver.click("menu:Plan");
    driver.click("Whatever the conversation passes on");
    driver.click("most: Search and read the web");
    driver.click("Create profile");
    let Command::SaveAgentProfile {
        draft,
        expected_digest,
    } = driver.sent_once()
    else {
        panic!("not a profile");
    };
    assert_eq!((draft.id.as_str(), expected_digest), ("fact-finder", None));
    assert_eq!(draft.mode, Some(Mode::Plan));
    assert_eq!(draft.capabilities, Some([Capability::Web].into()));
    assert_eq!((draft.model, draft.connection), (None, None));
}

#[gpui_kit::test]
fn a_teams_coordinator_is_not_one_of_its_members(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), Place::Agents, cx);
    driver.click("team:Release crew");
    driver.click("Edit");
    driver.click("Coordinator");
    driver.click("menu:Reviewer");
    driver.click("Save");
    assert_eq!(driver.sent(), [], "nobody is left to hand tasks to");
    driver.click("Members");
    driver.click("menu:Builder");
    driver.click("Save");
    let Command::SaveAgentTeam {
        draft,
        expected_digest,
    } = driver.sent_once()
    else {
        panic!("not a team");
    };
    assert_eq!(draft.coordinator, "reviewer");
    assert_eq!(draft.members, ["builder"]);
    assert!(expected_digest.is_some());
}

#[gpui_kit::test]
fn only_the_migration_that_was_shown_is_applied(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let Some(Reply::Migration(plan)) = (sample.answers)(&Command::MigrationPlan) else {
        panic!("no plan");
    };
    let mut driver = open(sample, Place::Agents, cx);
    driver.click("Review");
    assert_eq!(driver.sent(), [], "it is shown first");
    driver.click("Turn into agents");
    let digest = plan.digest;
    assert_eq!(driver.sent_once(), Command::ApplyMigration { digest });
}

#[gpui_kit::test]
fn a_request_opens_the_agent_it_is_about(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    let asking = sample.asking;
    let mut threads = sample.snapshot.threads.iter_mut();
    let thread = threads.find(|thread| thread.id == asking).unwrap();
    let request = &mut thread.app_requests[0].request;
    request.place = app::Place::Agent.name().to_owned();
    request.id = Some("mara".to_owned());
    request.changes.clear();
    let mut driver = open(sample, Place::Inbox, cx);
    let label = format!("Open {}", app::Place::Agent.label());
    driver.click(label.leak());
    // Mara is the one agent that is disabled.
    driver.click("More");
    assert!(driver.shows("menu:Enable"));
}

#[gpui_kit::test]
fn an_older_record_can_still_lead_and_allow_no_tool_calls(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    let mut all = sample.snapshot.staffing.iter_mut();
    let older = all.find(|staffing| staffing.agent == "ivo").unwrap();
    // Granted on the agent now, and no longer taken on a project.
    assert!(older.capabilities.insert(Capability::Browser));
    older.budget.tool_calls = 0;
    let older = older.clone();
    let mut driver = open(sample, Place::Agents, cx);
    driver.click("agent:Ivo");
    driver.click("staffing:agent-206");
    driver.click("menu:Make it the default agent");
    let Command::SetStaffing { staffing, expected } = driver.sent_once() else {
        panic!("not staffed");
    };
    assert_eq!(expected, Some(older.clone()));
    assert!(staffing.default && staffing.capabilities.iter().all(|c| c.toward_project()));
    driver.click("Access");
    driver.click("Tokens a day");
    driver.press("secondary-a");
    driver.paste("7000");
    driver.click("Save");
    let Command::SetStaffing { staffing, .. } = driver.sent_once() else {
        panic!("not staffed");
    };
    assert_eq!(staffing.budget, older.budget);
    assert_eq!(staffing.daily_tokens, Some(7000));
}

/// Answer `change`d profiles, teams or plans once `later` is set, as files
/// edited elsewhere are read.
fn edited_elsewhere(sample: &mut Sample, change: fn(&mut Reply)) -> Rc<Cell<bool>> {
    let (later, before) = (Rc::new(Cell::new(false)), sample.answers.clone());
    let edited = later.clone();
    sample.answers = Rc::new(move |command| {
        let mut answer = before(command);
        if let Some(reply) = answer.as_mut().filter(|_| edited.get()) {
            change(reply);
        }
        answer
    });
    later
}

#[gpui_kit::test]
fn an_editor_starts_from_the_files_as_they_are_now(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    let later = edited_elsewhere(&mut sample, |reply| match reply {
        Reply::AgentProfiles(profiles) => {
            for profile in &mut profiles.profiles {
                profile.digest.push_str("-later");
            }
        }
        Reply::Agent(agent) => agent.digest.push_str("-later"),
        Reply::Migration(plan) => plan.digest.push_str("-later"),
        _ => {}
    });
    let mut driver = open(sample, Place::Agents, cx);
    driver.click("agent:Rae");
    // The page has read them; no event tells it of the edits.
    later.set(true);
    driver.click("Edit");
    driver.click("Save");
    let (_, expected) = driver.saved_agent();
    assert!(expected.unwrap().ends_with("-later"));
    driver.press("escape");
    driver.settle();
    driver.click("Review");
    driver.click("Turn into agents");
    let Command::ApplyMigration { digest } = driver.sent_once() else {
        panic!("not migrated");
    };
    assert!(digest.ends_with("-later"));
    driver.press("escape");
    driver.settle();
    later.set(false);
    driver.click("profile:Reviewer");
    later.set(true);
    driver.click("Edit");
    driver.click("Save");
    let Command::SaveAgentProfile {
        expected_digest, ..
    } = driver.sent_once()
    else {
        panic!("not a profile");
    };
    assert!(expected_digest.unwrap().ends_with("-later"));
}

#[gpui_kit::test]
fn an_agent_names_its_managers_and_a_manager_its_team(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), Place::Agents, cx);
    driver.click("agent:Rae");
    assert!(driver.shows("opens:Mara"), "who reviews its work");
    driver.click("opens:Noor");
    for member in ["opens:Ivo", "opens:Rae"] {
        assert!(driver.shows(member), "{member} is on the team");
    }
    assert!(!driver.shows("opens:Noor"), "nobody manages the manager");
}

#[gpui_kit::test]
fn starter_agents_are_read_and_edited_before_any_is_added(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    // The gateway refuses the reviewer once.
    let refuse = Rc::new(Cell::new(true));
    let reads = Rc::new(Cell::new(0));
    let counted = reads.clone();
    super::answering(&mut sample, move |command| match command {
        Command::Agents => {
            counted.set(counted.get() + 1);
            None
        }
        Command::SaveAgent { draft, .. } if draft.id == "reviewer" && refuse.take() => Some(
            Reply::Error(ErrorReport::new(ErrorKind::Conflict, "it is there")),
        ),
        Command::SaveAgent { draft, .. } => Some(Reply::Agent(Box::new(Agent {
            definition: draft.clone(),
            digest: words(),
        }))),
        _ => None,
    });
    let mut driver = open(sample, Place::Agents, cx);
    driver.click("New");
    driver.click("menu:Starter agents");
    driver.click("starter:Coder");
    let name = words();
    driver.click("Name");
    driver.press("secondary-a");
    driver.paste(&name);
    driver.click("add:Planner");
    let before = reads.get();
    driver.click("Add agents");
    let added: Vec<AgentDraft> = saved(&mut driver);
    let ids: Vec<_> = added.iter().map(|draft| draft.id.as_str()).collect();
    assert_eq!(ids, ["coder", "reviewer"], "it stops at the refusal");
    assert_eq!(added[0].name, name);
    assert!(driver.shows("Add agents"), "the rest can still be added");
    assert!(reads.get() > before, "the page behind shows the one added");
    let before = reads.get();
    driver.click("Add agents");
    let added = saved(&mut driver);
    assert!(reads.get() > before, "the page shows them all");
    let ids: Vec<_> = added.iter().map(|draft| draft.id.as_str()).collect();
    assert_eq!(ids, ["reviewer", "researcher", "manager"]);
    let manager = &added[2];
    assert_eq!(manager.function, Function::Manage);
    assert_eq!(manager.routes, ["coder", "reviewer", "researcher"]);
    for draft in &added {
        assert!(draft.everywhere.is_empty(), "adding it grants it nothing");
        assert!(draft.model.is_some(), "it starts on the default model");
    }
    assert!(!driver.shows("Add agents"));
}

/// The agents added since the last call.
fn saved(driver: &mut Driver) -> Vec<AgentDraft> {
    // Each is added once the one before it is.
    for _ in a206_core::agents::starters() {
        driver.settle();
    }
    let sent = driver.sent().into_iter();
    sent.map(|command| match command {
        Command::SaveAgent {
            draft,
            expected_digest: None,
        } => draft,
        other => panic!("{other:?}"),
    })
    .collect()
}
