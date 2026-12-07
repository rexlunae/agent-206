//! Appearance is a workspace action, including when requested through an old URL.
use crate::route::Route;
use dioxus::history::History;
use fc_dioxus::prelude::*;
use std::{rc::Rc, sync::Arc};

#[derive(Clone)]
pub(crate) struct Open(pub Signal<bool>, Signal<bool>);

fn is_appearance(path: &str) -> bool {
    matches!(path.parse::<Route>(), Ok(Route::Appearance {}))
}

/// Install the product's modal action before the shared router creates entries.
/// All ordinary navigation stays with the renderer's existing history provider.
pub(crate) fn use_navigation() {
    let open = use_signal(|| false);
    let mut pending = use_signal(|| false);
    // The renderer's own history callbacks wake this loop. A reactive
    // context's receiver is a futures channel, so it works on every
    // renderer with no async runtime and no `tokio`. Both halves are made
    // once: a rerender must not leave an orphaned channel behind.
    let (host_navigation, host_events) = use_hook(|| {
        let (context, events) = dioxus::dioxus_core::ReactiveContext::new();
        (
            Arc::new(context),
            Arc::new(std::sync::Mutex::new(Some(events))),
        )
    });
    let open_loop = open;
    use_future(move || {
        let mut open = open_loop;
        let host_events = Arc::clone(&host_events);
        async move {
            use futures_util::StreamExt;
            let Some(mut host_events) = host_events.lock().ok().and_then(|mut slot| slot.take())
            else {
                return;
            };
            while host_events.next().await.is_some() {
                open.set(false);
            }
        }
    });
    let history_events = Arc::clone(&host_navigation);
    let history = use_hook(move || {
        let inner = dioxus::history::history();
        if is_appearance(&inner.current_route()) {
            inner.replace(Route::Workspace {}.to_string());
            pending.set(true);
        }
        let history = Rc::new(AppearanceNavigation {
            inner,
            open,
            host_navigation: history_events,
        }) as Rc<dyn History>;
        // Root-scope callbacks and the local router share this same provider.
        dioxus::dioxus_core::provide_root_context(history.clone());
        history
    });
    use_context_provider(|| Open(open, pending));
    use_context_provider(|| history);
}

pub(crate) fn use_open_pending(navigable: bool) {
    let state = use_context::<Open>();
    let mut open = state.0;
    let mut pending = state.1;
    use_effect(use_reactive!(|navigable| {
        if navigable && *pending.peek() {
            pending.set(false);
            open.set(true);
        }
    }));
}

struct AppearanceNavigation {
    inner: Rc<dyn History>,
    open: Signal<bool>,
    host_navigation: Arc<dioxus::dioxus_core::ReactiveContext>,
}
impl AppearanceNavigation {
    fn set_open(&self, value: bool) {
        if *self.open.peek() != value {
            let mut open = self.open;
            open.set(value);
        }
    }
}
impl History for AppearanceNavigation {
    fn current_route(&self) -> String {
        self.inner.current_route()
    }
    fn current_prefix(&self) -> Option<String> {
        self.inner.current_prefix()
    }
    fn can_go_back(&self) -> bool {
        self.inner.can_go_back()
    }
    fn can_go_forward(&self) -> bool {
        self.inner.can_go_forward()
    }
    fn go_back(&self) {
        self.set_open(false);
        self.inner.go_back();
    }
    fn go_forward(&self) {
        self.set_open(false);
        self.inner.go_forward();
    }
    fn push(&self, route: String) {
        let appearance = is_appearance(&route);
        self.set_open(appearance);
        if !appearance {
            self.inner.push(route);
        }
    }
    fn replace(&self, route: String) {
        let appearance = is_appearance(&route);
        self.set_open(appearance);
        if !appearance {
            self.inner.replace(route);
        }
    }
    fn external(&self, url: String) -> bool {
        self.inner.external(url)
    }
    fn updater(&self, callback: Arc<dyn Fn() + Send + Sync>) {
        let host_navigation = Arc::clone(&self.host_navigation);
        self.inner.updater(Arc::new(move || {
            // Both the renderer's own jump and the callback queued on this
            // provider are notifications: mark the subscribing effect stale so
            // it re-reads, whichever one the renderer drives.
            host_navigation.mark_dirty();
            callback();
        }));
    }
    fn include_prevent_default(&self) -> bool {
        self.inner.include_prevent_default()
    }
}
