//! The Graphs page: each decision graph drawn, followed through its runs,
//! turned off, written and deleted.
use super::{Driver, open, words};
use crate::places::Place;
use crate::sample::Sample;
use a206_core::graphs::{GraphDetail, GraphOwner, Replaces};
use a206_core::{Command, Reply};
use gpui_kit::TestAppContext;

/// The sample's agent's graph, as its gateway tells it.
fn graph(sample: &Sample) -> GraphDetail {
    let all = Command::Graphs { owner: None };
    let Some(Reply::Graphs(graphs)) = (sample.answers)(&all) else {
        panic!("no graphs");
    };
    let graph = Command::Graph {
        owner: graphs[0].owner.clone(),
        name: graphs[0].name.clone(),
    };
    match (sample.answers)(&graph) {
        Some(Reply::Graph(detail)) => *detail,
        other => panic!("{other:?}"),
    }
}

impl Driver<'_> {
    fn click_named(&mut self, scope: &str, name: &str) {
        self.click(format!("{scope}:{name}").leak());
    }
}

#[gpui_kit::test]
fn a_graph_is_drawn_and_its_steps_and_runs_open_on_a_click(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let detail = graph(&sample);
    let draft = &detail.graph.draft;
    let mut driver = open(sample, Place::Graphs, cx);
    driver.click_named("graph", &draft.name);
    for step in draft.nodes.keys() {
        assert!(driver.shows(format!("step:{step}").leak()), "{step}");
    }
    driver.click("step:explain");
    driver.click("run 3:Finished at done");
    assert!(!driver.shows("earlier run"), "it took the steps drawn");
    driver.click("run 2:Finished at done");
    assert!(driver.shows("earlier run"), "it took other steps, in words");
    assert_eq!(driver.sent(), [], "looking changes nothing");
    let (owner, name) = (detail.graph.owner, draft.name.clone());
    let enabled = !detail.graph.enabled;
    driver.click("Disable");
    let expected = Command::SetGraphEnabled {
        owner,
        name,
        enabled,
    };
    assert_eq!(driver.sent_once(), expected);
}

#[gpui_kit::test]
fn a_graph_is_edited_as_it_is_and_saved_only_when_it_can_be_read(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let graph = graph(&sample).graph;
    let mut driver = open(sample, Place::Graphs, cx);
    driver.click_named("graph", &graph.draft.name);
    driver.click("Edit");
    driver.click("Save");
    let expected = Command::SaveGraphOver {
        owner: graph.owner.clone(),
        draft: graph.draft.clone(),
        replaces: Replaces::Graph {
            id: graph.id,
            revision: graph.revision,
        },
    };
    assert_eq!(driver.sent_once(), expected, "what nobody changed stays");

    let mut draft = graph.draft;
    draft.description = words();
    let written = serde_json::to_string(&draft).unwrap();
    driver.click("Definition");
    driver.press("secondary-a");
    driver.paste(&written[..written.len() - 1]);
    driver.click("Save");
    assert_eq!(driver.sent(), [], "it ends too early");
    driver.paste("}");
    driver.click("Save");
    let mut expected = Command::SaveGraphOver {
        owner: graph.owner,
        draft,
        replaces: Replaces::Graph {
            id: graph.id,
            revision: graph.revision,
        },
    };
    assert_eq!(driver.sent_once(), expected);

    // Another name makes a second graph, and must not hit a third.
    let Command::SaveGraphOver {
        draft, replaces, ..
    } = &mut expected
    else {
        unreachable!("it was made above");
    };
    draft.name = "again".to_owned();
    *replaces = Replaces::Nothing;
    driver.click("Definition");
    driver.press("secondary-a");
    driver.paste(&serde_json::to_string(&draft).unwrap());
    driver.click("Save");
    assert_eq!(driver.sent_once(), expected);
}

#[gpui_kit::test]
fn a_new_graph_goes_to_the_agent_chosen(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let mut draft = graph(&sample).graph.draft;
    draft.name = "again".to_owned();
    let mut driver = open(sample, Place::Graphs, cx);
    driver.click("New graph");
    driver.click("Save");
    assert_eq!(driver.sent(), [], "the example has no name");
    driver.click("Definition");
    driver.press("secondary-a");
    driver.paste(&serde_json::to_string(&draft).unwrap());
    driver.click("For");
    driver.click("menu:Ivo");
    driver.click("Save");
    let agent = "ivo".to_owned();
    let owner = GraphOwner::Agent { agent };
    let expected = Command::SaveGraphOver {
        owner,
        draft,
        replaces: Replaces::Nothing,
    };
    assert_eq!(driver.sent_once(), expected, "no graph is replaced unseen");
}

#[gpui_kit::test]
fn a_graph_is_deleted_only_once_the_user_agrees(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let graph = graph(&sample).graph;
    let mut driver = open(sample, Place::Graphs, cx);
    driver.click_named("more", &graph.draft.name);
    driver.click("menu:Delete…");
    assert_eq!(driver.sent(), [], "it asks first");
    driver.confirm();
    let (owner, name) = (graph.owner, graph.draft.name);
    assert_eq!(driver.sent_once(), Command::DeleteGraph { owner, name });
}
