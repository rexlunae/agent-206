//! A field that finds one of many things by its name: a time zone, a
//! conversation. A few fixed choices are for [`crate::ui::choice`].
use gpui_kit::component::Sizable;
use gpui_kit::component::searchable_list::{SearchableListItem, SearchableVec};
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Entity, IntoElement, SharedString, Window, div};

/// Something to find, by the name it shows.
#[derive(Clone)]
pub struct Named<T> {
    value: T,
    label: SharedString,
}

impl<T> Named<T> {
    pub fn new(value: T, label: impl Into<SharedString>) -> Self {
        let label = label.into();
        Self { value, label }
    }

    pub fn value(&self) -> &T {
        &self.value
    }
}

impl<T: Clone + PartialEq> SearchableListItem for Named<T> {
    type Value = T;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &T {
        &self.value
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let selector = format!("menu:{}", self.label);
        div()
            .debug_selector(move || selector)
            .truncate()
            .child(self.label.clone())
    }
}

pub type Finder<T> = SelectState<SearchableVec<Named<T>>>;

/// A field that finds one of `all`, starting at `chosen`. `on_pick` hears
/// what the user picks.
pub fn finder<V: 'static, T: Clone + PartialEq + 'static>(
    all: Vec<Named<T>>,
    chosen: Option<&T>,
    window: &mut Window,
    cx: &mut Context<V>,
    on_pick: impl Fn(&mut V, T, &mut Context<V>) + 'static,
) -> Entity<Finder<T>> {
    let state = cx.new(|cx| {
        let mut state = SelectState::new(SearchableVec::new(all), None, window, cx);
        if let Some(chosen) = chosen {
            state.set_selected_value(chosen, window, cx);
        }
        state.searchable(true)
    });
    cx.subscribe(&state, move |view, _, event: &SelectEvent<_>, cx| {
        let SelectEvent::Confirm(Some(value)) = event else {
            return;
        };
        on_pick(view, value.clone(), cx);
        cx.notify();
    })
    .detach();
    state
}

/// Offer `all` instead, with `chosen` picked.
pub fn offer<T: Clone + PartialEq + 'static>(
    state: &Entity<Finder<T>>,
    all: Vec<Named<T>>,
    chosen: Option<&T>,
    window: &mut Window,
    cx: &mut App,
) {
    state.update(cx, |state, cx| {
        state.set_items(SearchableVec::new(all), window, cx);
        match chosen {
            Some(chosen) => state.set_selected_value(chosen, window, cx),
            None => state.set_selected_index(None, window, cx),
        }
    });
}

/// The control of `state`. `what` names it for tests and assistive
/// technology.
pub fn field<T: Clone + PartialEq + 'static>(
    what: &'static str,
    state: &Entity<Finder<T>>,
) -> AnyElement {
    crate::ui::filled(
        what,
        Select::new(state)
            .small()
            .accessibility_label(what)
            .placeholder("Choose")
            .search_placeholder("Find"),
    )
}
