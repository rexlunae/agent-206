//! Typing into a conversation's composer at desktop timing.
//!
//! On desktop a render reaches the webview a frame after the keys that caused
//! it. `fc_dioxus::testing::LateHost` reproduces that without a desktop: each
//! key changes the field and reaches Rust at once, and the render it causes is
//! applied after the next key. A field given its text back on every render
//! loses keys and its caret here, as the composer did.
use super::{Drafts, Workspace};
use a206_core::{Mode, Snapshot, Thread};
use fc_dioxus::prelude::*;
use fc_dioxus::testing::LateHost;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// What the test app shows: one conversation, its drafts, and the snapshot it
/// reads, which a test changes as the gateway would while someone types.
#[derive(Clone)]
struct Fixture {
    id: Uuid,
    data: Signal<Snapshot>,
    drafts: Drafts,
}

#[derive(Clone, Debug, PartialEq, Routable)]
enum TypingRoute {
    #[route("/")]
    TypingView {},
}

#[component]
fn TypingView() -> Element {
    let fixture = use_context::<Fixture>();
    let mut state = crate::route::tests::loaded_state(fixture.data.peek().clone());
    state.data = fixture.data;
    use_context_provider(|| state);
    use_context_provider(|| fixture.drafts);
    rsx! { Workspace { id: fixture.id, split: None, message: None } }
}

fn typing_app() -> Element {
    rsx! { Router::<TypingRoute> {} }
}

/// The conversation's composer, showing `draft` and focused with the caret
/// after `caret` characters.
fn composer(draft: &str, caret: usize) -> (LateHost, Fixture) {
    let thread = Thread::new("Typing".to_owned(), Mode::Chat);
    let id = thread.id;
    let mut snapshot = crate::empty_snapshot();
    snapshot.threads = vec![thread];
    let dom = VirtualDom::new(typing_app);
    let fixture = dom.in_scope(ScopeId::ROOT, || {
        let drafts = Drafts::new();
        drafts.of(id).text.set(draft.to_owned());
        Fixture {
            id,
            data: Signal::new(snapshot),
            drafts,
        }
    });
    dom.provide_root_context(fixture.clone());
    dom.provide_root_context(std::rc::Rc::new(dioxus::history::MemoryHistory::default())
        as std::rc::Rc<dyn dioxus::history::History>);
    let mut host = LateHost::from_dom(dom);
    let index = host
        .fields()
        .position(|field| field.text() == draft)
        .expect("the composer shows its draft");
    assert!(host.focus(index));
    host.set_caret(caret);
    (host, fixture)
}

/// The composer's text as its owner holds it.
fn owner(host: &mut LateHost, fixture: &Fixture) -> String {
    let drafts = fixture.drafts;
    let id = fixture.id;
    host.dom()
        .in_scope(ScopeId::ROOT, || drafts.of(id).text.peek().clone())
}

#[test]
fn fast_typing_in_the_middle_of_a_draft_keeps_every_key_and_the_caret() {
    let (mut host, fixture) = composer("hello world", 5);
    host.type_text(", big");
    host.settle();
    let field = host.field().expect("the composer is still focused");
    assert_eq!(
        (field.text(), field.caret(), field.writes()),
        ("hello, big world", 10, 0)
    );
    assert_eq!(owner(&mut host, &fixture), "hello, big world");
}

#[test]
fn snapshots_arriving_while_typing_leave_the_field_alone() {
    let (mut host, fixture) = composer("hello world", 5);
    let mut data = fixture.data;
    for (index, key) in ", big".chars().enumerate() {
        host.type_text(&key.to_string());
        // A streamed reply re-renders the conversation between keys.
        host.dom().in_scope(ScopeId::ROOT, || {
            data.write().threads[0].title = format!("Typing {index}");
        });
    }
    host.settle();
    let field = host.field().expect("the composer is still focused");
    assert_eq!(
        (field.text(), field.caret(), field.writes()),
        ("hello, big world", 10, 0)
    );
    assert_eq!(owner(&mut host, &fixture), "hello, big world");
}

#[test]
fn the_draft_outlives_the_composer_and_sign_out_empties_it() {
    let (mut host, fixture) = composer("hello world", 11);
    host.type_text("!");
    host.settle();
    let drafts = fixture.drafts;
    let id = fixture.id;
    // Kept as typed, with nothing copied on the way.
    assert_eq!(owner(&mut host, &fixture), "hello world!");
    host.dom().in_scope(ScopeId::ROOT, || drafts.clear());
    host.settle();
    let field = host.field().expect("the composer is still on screen");
    assert_eq!((field.text(), field.writes()), ("", 1));
    let left = host
        .dom()
        .in_scope(ScopeId::ROOT, || drafts.of(id).text.peek().clone());
    assert_eq!(left, "");
}

/// The components a keystroke renders, by name, recorded from the "render"
/// span Dioxus opens for each component it runs.
#[derive(Clone, Default)]
struct Renders(Arc<Mutex<Vec<String>>>);

struct ScopeName(Option<String>);
impl tracing::field::Visit for ScopeName {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "scope" {
            // The component's path, such as `a206_ui::conversation::Workspace`.
            let path = format!("{value:?}");
            self.0 = path.rsplit("::").next().map(str::to_owned);
        }
    }
}

impl tracing::Subscriber for Renders {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.is_span() && metadata.name() == "render"
    }
    fn new_span(&self, span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        let mut name = ScopeName(None);
        span.record(&mut name);
        if let (Some(name), Ok(mut renders)) = (name.0, self.0.lock()) {
            renders.push(name);
        }
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, _: &tracing::Event<'_>) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// The components rendered on this thread while `run` runs.
fn renders_during(run: impl FnOnce()) -> Vec<String> {
    let renders = Renders::default();
    // With a single dispatcher registered, tracing settles whether a span is
    // ever made by asking whichever thread reaches it first, and a test
    // running beside this one would switch these spans off for good. With
    // two registered it asks both.
    let _second = tracing::Dispatch::new(Renders::default());
    tracing::subscriber::with_default(renders.clone(), run);
    renders.0.lock().map(|r| r.clone()).unwrap_or_default()
}

#[test]
fn a_keystroke_renders_the_field_and_what_shows_the_draft_not_the_conversation() {
    let (mut host, _fixture) = composer("hello", 5);
    let rendered = renders_during(|| {
        host.type_text(" there");
        host.settle();
    });
    // The counter sees renders: the send button follows what is typed.
    assert!(
        rendered.iter().any(|name| name == "PrimaryButton"),
        "{rendered:?}"
    );
    // Typing must not re-render the composer, its toolbar or the transcript:
    // that work was repeated on every key and grew with the conversation.
    for heavy in [
        "Workspace",
        "Conversation",
        "Transcript",
        "Composer",
        "RunSettings",
        "UsageWidgets",
        "DetailsPopover",
        "StagedAttachments",
        "AttachButton",
    ] {
        assert!(
            !rendered.iter().any(|name| name == heavy),
            "a keystroke rendered {heavy}: {rendered:?}"
        );
    }
}
