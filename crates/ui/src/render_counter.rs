//! The components Dioxus renders, by name, for tests that check what a change
//! renders: a keystroke, or a snapshot from the gateway.
use std::sync::{Arc, Mutex};

/// The components rendered, by name, recorded from the "render" span Dioxus
/// opens for each component it runs.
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

/// The components rendered on this thread while `run` runs, by name, in the
/// order they rendered.
pub(crate) fn renders_during(run: impl FnOnce()) -> Vec<String> {
    let renders = Renders::default();
    // With a single dispatcher registered, tracing settles whether a span is
    // ever made by asking whichever thread reaches it first, and a test
    // running beside this one would switch these spans off for good. With
    // two registered it asks both.
    let _second = tracing::Dispatch::new(Renders::default());
    tracing::subscriber::with_default(renders.clone(), run);
    renders.0.lock().map(|r| r.clone()).unwrap_or_default()
}
