//! What a snapshot from the gateway renders across the whole app.
//!
//! The client polls the gateway every two seconds, and while a reply streams
//! each poll brings a changed snapshot. A component that reads the whole
//! snapshot while rendering renders again on every one of them, and so does
//! each child it gives markup or a new closure: a token streamed into one
//! message once re-rendered some 360 components, among them the sidebar, the
//! closed command palette's rows, the composer's toolbar and the inspector,
//! to change one paragraph. Components read the snapshot through the
//! `use_snapshot` and `use_thread` memos instead. These tests render the real
//! app at a conversation whose reply is running and check what a poll renders.
use crate::render_counter::renders_during;
use crate::route::Route;
use crate::{Preloaded, State, empty_snapshot};
use a206_core::{
    Catalog, CodingBackend, Message, Mode, ModelInfo, ModelKey, PlanStatus, PlanStep, Project,
    ProviderApi, ProviderConfig, Role, RunState, Snapshot, Thread,
};
use dioxus::core::NoOpMutations;
use dioxus::history::{History, MemoryHistory};
use dioxus::prelude::*;
use std::collections::BTreeSet;
use std::rc::Rc;
use uuid::Uuid;

/// The whole app at a conversation whose reply is running.
struct Running {
    dom: VirtualDom,
    state: State,
    /// The conversation on screen.
    open: Uuid,
    /// A conversation the list shows but that is not open.
    other: Uuid,
}

fn conversation(title: String, messages: usize) -> Thread {
    let mut thread = Thread::new(title, Mode::Chat);
    thread.messages = (0..messages)
        .map(|i| {
            let role = if i % 2 == 0 {
                Role::User
            } else {
                Role::Assistant
            };
            let text = format!("Message {i}, with **emphasis** and `code`.");
            Message::new(role, text, i as u64 + 1, CodingBackend::default())
        })
        .collect();
    thread
}

/// A connection whose catalog lists one model, all named at random.
fn connection() -> (ProviderConfig, Catalog, ModelKey) {
    let provider = ProviderConfig {
        id: Uuid::new_v4(),
        label: Uuid::new_v4().to_string(),
        base_url: "https://example.test".into(),
        api: ProviderApi::default(),
        credential: None,
        shared: false,
    };
    let key = ModelKey {
        provider: provider.id,
        model: Uuid::new_v4().to_string(),
    };
    let catalog = Catalog {
        provider: provider.id,
        source: Uuid::new_v4().to_string(),
        fetched_at: 1,
        expires_at: u64::MAX,
        models: vec![ModelInfo {
            key: key.clone(),
            name: Uuid::new_v4().to_string(),
            context_limit: None,
            output_limit: None,
            input_cost_per_token: None,
            output_cost_per_token: None,
            image_input: None,
            reasoning: None,
            reasoning_efforts: vec![],
            reasoning_object: false,
        }],
        balance: None,
        balance_currency: None,
        token_balance: None,
    };
    (provider, catalog, key)
}

/// The app at a long conversation in a project, with a model, a plan, a
/// subagent and a reply running, beside enough other conversations to fill
/// the sidebar and the command palette.
fn running() -> Running {
    let (provider, catalog, key) = connection();
    let project = Project {
        id: Uuid::new_v4(),
        name: Uuid::new_v4().to_string(),
        root: "/tmp/streaming".to_string(),
        manager: Uuid::new_v4(),
    };
    let mut open = conversation(Uuid::new_v4().to_string(), 40);
    open.state = RunState::Running;
    open.project = Some(project.id);
    open.model = Some(key.clone());
    open.subagent_models = BTreeSet::from([key]);
    open.plan = PlanStatus::ALL
        .into_iter()
        .map(|status| PlanStep {
            text: Uuid::new_v4().to_string(),
            status,
        })
        .collect();
    let mut delegated = conversation(Uuid::new_v4().to_string(), 2);
    delegated.parent = Some(open.id);
    let others: Vec<Thread> = (0..20)
        .map(|_| conversation(Uuid::new_v4().to_string(), 4))
        .collect();
    // The newest conversation, at the top of the conversation list.
    let other = others.last().map(|t| t.id).expect("other conversations");
    let id = open.id;
    let mut snapshot = empty_snapshot();
    snapshot.settings.providers.push(provider);
    snapshot.catalogs.push(catalog);
    snapshot.projects.push(project);
    snapshot.threads = [open, delegated].into_iter().chain(others).collect();

    crate::route::tests::configured();
    let mut dom = VirtualDom::new(crate::App);
    let path = Route::Chat {
        gateway: None,
        id,
        split: None,
        message: None,
    }
    .to_string();
    dom.provide_root_context(Rc::new(MemoryHistory::with_initial_path(path)) as Rc<dyn History>);
    dom.provide_root_context(Preloaded(snapshot));
    dom.rebuild_in_place();
    // Mount-time work renders a few times more: effects, and loads that the
    // preloaded snapshot fails at once. A poll is measured once it is done.
    let settled =
        (0..20).any(|_| renders_during(|| dom.render_immediate(&mut NoOpMutations)).is_empty());
    assert!(settled, "the app never stops rendering");
    let state = crate::state::provided::<State>(&dom).expect("the shell provides the app's state");
    // The details and their sections are closed until asked for. Open them
    // all, so everything they show is on screen while the reply streams.
    let details = crate::state::provided::<crate::conversation::Details>(&dom)
        .expect("the shell provides the state of the details");
    dom.in_scope(ScopeId::ROOT, || {
        let crate::conversation::Details {
            mut open,
            mut expanded,
        } = details;
        open.set(Some(id));
        expanded.set(true);
    });
    let settled =
        (0..20).any(|_| renders_during(|| dom.render_immediate(&mut NoOpMutations)).is_empty());
    assert!(settled, "the app never stops rendering with details open");
    assert!(
        dioxus_ssr::render(&dom).contains("Close every section"),
        "the details did not open"
    );
    Running {
        dom,
        state,
        open: id,
        other,
    }
}

impl Running {
    /// What a poll renders that brings the latest snapshot with `change`.
    fn poll(&mut self, change: impl FnOnce(&mut Snapshot)) -> Vec<String> {
        let mut polled = self.state.data.peek().clone();
        change(&mut polled);
        assert!(
            *self.state.data.peek() != polled,
            "the poll changes nothing"
        );
        let mut data = self.state.data;
        let dom = &mut self.dom;
        renders_during(|| {
            dom.in_scope(ScopeId::ROOT, || data.set(polled));
            dom.render_immediate(&mut NoOpMutations);
        })
    }
}

/// A token streamed into the reply that ends conversation `thread`.
fn stream_into(thread: Uuid, token: &str) -> impl FnOnce(&mut Snapshot) {
    let token = token.to_owned();
    move |snapshot| {
        let reply = snapshot
            .threads
            .iter_mut()
            .find(|t| t.id == thread)
            .and_then(|t| t.messages.last_mut())
            .expect("the conversation has a reply");
        reply.text.push_str(&token);
        snapshot.last_event += 1;
    }
}

#[test]
fn a_reply_streaming_into_another_conversation_renders_nothing() {
    let mut app = running();
    let other = app.other;
    let rendered = app.poll(stream_into(other, " more"));
    assert!(
        rendered.is_empty(),
        "a reply in a conversation that is not on screen rendered {rendered:?}"
    );
}

#[test]
fn a_reply_streaming_into_the_open_conversation_renders_its_message_alone() {
    let mut app = running();
    let token = format!(" {}", Uuid::new_v4().simple());
    let open = app.open;
    let rendered = app.poll(stream_into(open, &token));
    assert!(dioxus_ssr::render(&app.dom).contains(&token));
    // The message the token went into renders, and none of the others.
    let messages = rendered
        .iter()
        .filter(|name| *name == "ChatMessage")
        .count();
    assert_eq!(messages, 1, "{rendered:?}");
    // Nothing around the transcript shows its messages.
    for around in [
        "Sidebar",
        "NavLink",
        "ConversationPane",
        "ConversationRow",
        "View",
        "Page",
        "History",
        "CommandPalette",
        "PaletteRow",
        "SettingsDialog",
        "ModePromptsDialog",
        "AppearanceDialog",
        "TaskDialog",
        "GeneralContent",
        "ProvidersContent",
        "ModePromptsEditor",
        "Workspace",
        "WorkspaceActions",
        "ThreadPlan",
        "Composer",
        "RunSettings",
        "ModelSelector",
        "UsageWidgets",
        "Inspector",
        "Sections",
        "Section",
        "Overview",
        "Usage",
        "ContextWindow",
        "ContextControls",
        "BackendControls",
        "BackendGrant",
        "SubagentModel",
        "Delegation",
        "Subagents",
        "RunBudgets",
        "ToolPermissions",
        "Delegate",
        "StartTeam",
    ] {
        assert!(
            !rendered.iter().any(|name| name == around),
            "a streamed token rendered {around}: {rendered:?}"
        );
    }
}

#[test]
fn what_the_parts_around_a_transcript_show_still_follows_the_snapshot() {
    let mut app = running();
    let (open, other) = (app.open, app.other);
    let renamed = Uuid::new_v4().to_string();
    let rendered = app.poll(|snapshot| {
        for thread in &mut snapshot.threads {
            if thread.id == other {
                thread.title.clone_from(&renamed);
            }
            if thread.id == open {
                thread.state = RunState::Complete;
            }
        }
    });
    let html = dioxus_ssr::render(&app.dom);
    // The conversation list shows the new title, the sidebar stops counting
    // the finished reply as running, and its Stop button is Send again.
    for follows in ["ConversationPane", "Sidebar"] {
        assert!(
            rendered.iter().any(|name| name == follows),
            "{follows} did not follow the snapshot: {rendered:?}"
        );
    }
    assert!(html.contains(&renamed), "{html}");
    assert!(
        html.contains("Send message") && !html.contains("Stop response"),
        "{html}"
    );
}

#[test]
fn a_reply_streaming_while_viewing_inbox_or_running_renders_nothing() {
    let mut app = running();
    let open = app.open;
    for route in [Route::Inbox {}, Route::Running {}] {
        app.dom.in_scope(ScopeId::ROOT, || {
            app.state.navigator.push(route.clone());
        });
        let settled = (0..20)
            .any(|_| renders_during(|| app.dom.render_immediate(&mut NoOpMutations)).is_empty());
        assert!(settled, "app did not settle on {route:?}");

        let rendered = app.poll(|snapshot| {
            let thread = snapshot
                .threads
                .iter_mut()
                .find(|t| t.id == open)
                .expect("running thread");
            thread.messages.last_mut().unwrap().text.push_str(" token");
        });
        assert!(
            rendered.is_empty(),
            "a streamed token re-rendered {rendered:?} while viewing {route:?}"
        );
    }
}
