use super::*;
use a206_core::{Capability, Mode};
use dioxus::history::{History, MemoryHistory};
use std::rc::Rc;

fn thread(parent: Option<Uuid>, state: RunState) -> Thread {
    let mut thread = Thread::new(format!("t-{}", Uuid::new_v4().simple()), Mode::Plan);
    thread.parent = parent;
    thread.state = state;
    thread
}

#[derive(Clone, Debug, PartialEq, Routable)]
enum Fixture {
    #[route("/")]
    Page {},
}

#[component]
fn Page() -> Element {
    let (snapshot, id) = use_context::<(Snapshot, Uuid)>();
    let state = crate::route::tests::loaded_state(snapshot);
    use_context_provider(|| state);
    rsx! { Subagents { thread: id } }
}

fn render(threads: Vec<Thread>, id: Uuid) -> String {
    fn app() -> Element {
        rsx! { Router::<Fixture> {} }
    }
    let mut snapshot = crate::empty_snapshot();
    snapshot.threads = threads;
    let mut dom = VirtualDom::new(app);
    dom.provide_root_context((snapshot, id));
    dom.provide_root_context(Rc::new(MemoryHistory::default()) as Rc<dyn History>);
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

#[test]
fn the_tree_shows_every_descendant_nested_with_its_state() {
    let root = thread(None, RunState::Idle);
    let child = thread(Some(root.id), RunState::Running);
    let grandchild = thread(Some(child.id), RunState::Failed);
    let sibling = thread(Some(root.id), RunState::Complete);
    let unrelated = thread(None, RunState::Idle);
    let threads = vec![
        root.clone(),
        child.clone(),
        grandchild.clone(),
        sibling.clone(),
        unrelated.clone(),
    ];
    let html = render(threads.clone(), root.id);
    for t in [&child, &grandchild, &sibling] {
        assert!(html.contains(&format!("/conversations/{}", t.id)), "{html}");
    }
    assert!(!html.contains(&unrelated.title) && !html.contains(&root.title));
    // The grandchild sits in a nested list after its parent.
    let nested = html.find("fc-nav__list--nested").expect("nested list");
    assert!(html.find(&child.title).unwrap() < nested);
    assert!(nested < html.find(&grandchild.title).unwrap());
    for label in ["Running", "Failed", "Done"] {
        assert!(html.contains(label), "{label}: {html}");
    }

    // A subagent links back to where it was delegated from.
    let html = render(threads, grandchild.id);
    assert!(html.contains("Delegated from") && html.contains(&child.title));
    assert!(html.contains("No helpers yet."));
    let html = render(vec![grandchild.clone()], grandchild.id);
    assert!(html.contains("a conversation that no longer exists"));
}

#[test]
fn a_cycle_in_parent_links_ends_instead_of_recursing() {
    let mut first = thread(None, RunState::Idle);
    let second = thread(Some(first.id), RunState::Idle);
    first.parent = Some(second.id);
    let html = render(vec![first.clone(), second.clone()], first.id);
    // Linked once from the tree and once back as the delegator.
    assert_eq!(
        html.matches(&format!("/conversations/{}", second.id))
            .count(),
        2,
        "{html}"
    );

    // A cycle at the depth limit is not reported as further subagents.
    let mut chain = vec![thread(None, RunState::Idle)];
    for _ in 0..6 {
        let parent = chain.last().map(|t| t.id);
        chain.push(thread(parent, RunState::Idle));
    }
    chain[0].parent = chain.last().map(|t| t.id);
    let html = render(chain.clone(), chain[0].id);
    assert!(!html.contains("More helpers inside"), "{html}");
    chain.push(thread(chain.last().map(|t| t.id), RunState::Idle));
    let html = render(chain.clone(), chain[0].id);
    assert!(html.contains("More helpers inside"), "{html}");
}

#[test]
fn a_long_chain_shows_its_first_levels_and_continues_from_the_last() {
    let root = thread(None, RunState::Idle);
    let mut chain = vec![root.clone()];
    for _ in 0..1_000 {
        let parent = chain.last().map(|t| t.id);
        chain.push(thread(parent, RunState::Idle));
    }
    let linked = |html: &str, t: &Thread| html.contains(&format!("/conversations/{}", t.id));
    // From any conversation, the next six levels are shown, the last of
    // them marked as having more; opening it shows the following ones.
    for start in [0, 6, chain.len() - 2] {
        let html = render(chain.clone(), chain[start].id);
        let shown = &chain[start + 1..chain.len().min(start + 7)];
        assert!(shown.iter().all(|t| linked(&html, t)), "{html}");
        let rest = &chain[(start + 7).min(chain.len())..];
        assert!(rest.iter().all(|t| !linked(&html, t)));
        assert_eq!(html.contains("More helpers inside"), !rest.is_empty());
    }
}

#[test]
fn each_helper_shows_what_it_was_given_beside_what_its_parent_held() {
    let mut root = thread(None, RunState::Idle);
    root.mode = Mode::Code;
    root.grant.capabilities = [Capability::ReadWorkspace, Capability::WriteWorkspace].into();
    let mut helper = thread(Some(root.id), RunState::Running);
    helper.grant.capabilities = [Capability::ReadWorkspace].into();
    helper.named_tools = Some(["read_file".to_owned()].into());
    helper.works_as = Some(Box::new(a206_core::agents::ThreadAgent {
        id: "rae".into(),
        name: "Rae".into(),
        digest: String::new(),
        role: String::new(),
        personality: None,
        instructions: String::new(),
        skills: vec![],
        deleted: false,
    }));
    let html = render(vec![root.clone(), helper.clone()], root.id);
    assert!(html.contains("As Rae"), "{html}");
    let given = Capability::ReadWorkspace.label();
    let held = format!(
        "{}, {}",
        Capability::ReadWorkspace.label(),
        Capability::WriteWorkspace.label()
    );
    let tools = "tools named for it (each still needs its capabilities): read_file.";
    let line = format!("Given {given}; its parent holds {held} now; {tools}");
    assert!(html.contains(&line), "{html}");
    assert!(!html.contains("only what its parent also holds"), "{html}");
    // The parent's grant may shrink after the helper started: the helper
    // keeps only what both hold, and the line says so.
    root.grant.capabilities = [Capability::WriteWorkspace].into();
    let html = render(vec![root.clone(), helper], root.id);
    let held = Capability::WriteWorkspace.label();
    let line = format!(
        "Given {given}; its parent holds {held} now; {tools} It uses only what its parent also holds."
    );
    assert!(html.contains(&line), "{html}");
}

/// A grant lost above the parent is lost by the parent too, as the gateway
/// decides it, so a nested helper's line says so.
#[test]
fn a_grant_lost_further_up_shows_in_a_nested_helpers_line() {
    let read = Capability::ReadWorkspace;
    let mut root = thread(None, RunState::Idle);
    root.grant.capabilities = [read].into();
    let mut coordinator = thread(Some(root.id), RunState::Running);
    coordinator.grant.capabilities = [read].into();
    let mut member = thread(Some(coordinator.id), RunState::Running);
    member.grant.capabilities = [read].into();
    let line = |held: &str| format!("Given {}; its parent holds {held} now;", read.label());
    let html = render(
        vec![root.clone(), coordinator.clone(), member.clone()],
        root.id,
    );
    assert!(html.contains(&line(read.label())), "{html}");
    assert!(!html.contains("only what its parent also holds"), "{html}");
    // Only the root loses it; the coordinator's stored grant is unchanged.
    root.grant.capabilities.clear();
    let id = root.id;
    let html = render(vec![root, coordinator, member], id);
    assert!(html.contains(&line("nothing")), "{html}");
    assert_eq!(
        html.matches("It uses only what its parent also holds.")
            .count(),
        2,
        "{html}"
    );
}

#[derive(Clone, Debug, PartialEq, Routable)]
enum CardFixture {
    #[route("/")]
    CardPage {},
}

#[component]
fn CardPage() -> Element {
    let (snapshot, call) = use_context::<(Snapshot, a206_core::ToolCall)>();
    let state = crate::route::tests::loaded_state(snapshot);
    use_context_provider(|| state);
    rsx! { crate::tools::ToolTrace { call } }
}

fn render_card(threads: Vec<Thread>, call: a206_core::ToolCall) -> String {
    fn app() -> Element {
        rsx! { Router::<CardFixture> {} }
    }
    let mut snapshot = crate::empty_snapshot();
    snapshot.threads = threads;
    let mut dom = VirtualDom::new(app);
    dom.provide_root_context((snapshot, call));
    dom.provide_root_context(Rc::new(MemoryHistory::default()) as Rc<dyn History>);
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

/// A finished `helper_spawn` call naming `helper`.
fn spawned(helper: Uuid) -> a206_core::ToolCall {
    serde_json::from_value(serde_json::json!({
        "id": "call",
        "tool": "helper_spawn",
        "arguments": "{}",
        "digest": "",
        "state": "succeeded",
        "output": serde_json::json!({"thread": helper, "state": "running"}).to_string(),
    }))
    .unwrap()
}

#[test]
fn a_helper_shows_a_card_where_its_parent_started_it() {
    let parent = thread(None, RunState::Running);
    let mut helper = thread(Some(parent.id), RunState::Running);
    helper.report = Some(Box::new(a206_core::HelperReport {
        status: "Reading the failing test".into(),
        detail: Some("It times out on CI only".into()),
        progress: Some(30),
        at: 0,
        number: 1,
    }));
    let html = render_card(vec![parent, helper.clone()], spawned(helper.id));
    for shown in [
        helper.title.as_str(),
        "Reading the failing test (30%)",
        "It times out on CI only",
        "Messages and steering",
        "Steer this helper",
        "Pause",
        "Stop",
        "Open conversation",
    ] {
        assert!(html.contains(shown), "{shown} missing: {html}");
    }
    assert!(html.contains(&format!("/conversations/{}", helper.id)));
    assert!(!html.contains(">Resume<"));

    // Paused, it offers Resume instead; finished, it offers to continue.
    helper.paused = true;
    let html = render_card(vec![helper.clone()], spawned(helper.id));
    assert!(html.contains("Resume") && html.contains("Paused"), "{html}");
    helper.paused = false;
    helper.state = RunState::Complete;
    let html = render_card(vec![helper.clone()], spawned(helper.id));
    assert!(html.contains("Send this helper more") && !html.contains(">Stop<"));
    // A helper that is gone says so.
    let html = render_card(vec![], spawned(helper.id));
    assert!(html.contains("This helper no longer exists"));
}

#[test]
fn a_refused_message_to_a_helper_comes_back_to_be_sent_again() {
    let parent = thread(None, RunState::Running);
    let helper = thread(Some(parent.id), RunState::Complete);
    let mut snapshot = crate::empty_snapshot();
    snapshot.threads = vec![parent, helper.clone()];
    let call = spawned(helper.id);
    let sent = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let heard = sent.clone();
    let mut page = crate::route::tests::Live::page_answering(
        snapshot,
        move || rsx! { crate::tools::ToolTrace { call: call.clone() } },
        move |command| match command {
            a206_core::Command::Send { text, .. } => {
                heard.borrow_mut().push(text.clone());
                Some(a206_core::Reply::Error(a206_core::ErrorReport::new(
                    a206_core::ErrorKind::PermissionDenied,
                    "over the day's token budget",
                )))
            }
            _ => None,
        },
    );
    page.type_into("fc-input", "Check the Windows job too");
    page.click("fc-btn--primary");
    page.work();
    let html = page.html();
    assert!(html.contains("Message not sent"), "{html}");
    // The text came back, so sending again sends it again.
    page.click("fc-btn--primary");
    page.work();
    assert_eq!(
        *sent.borrow(),
        ["Check the Windows job too", "Check the Windows job too"]
    );
}

#[test]
fn a_helper_started_under_the_old_tool_name_shows_its_card() {
    let helper = thread(None, RunState::Running);
    let mut call = spawned(helper.id);
    call.tool = "subagent_spawn".into();
    let html = render_card(vec![helper.clone()], call);
    assert!(html.contains("Open conversation"), "{html}");
}
