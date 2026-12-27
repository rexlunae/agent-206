//! Choosing a model as an agent names it: from every model the connections
//! list, found by typing part of its name.
pub mod field;
pub mod pick;

use crate::ui;
use a206_core::{AgentModel, ModelKey, Snapshot, words};
use gpui_kit::component::searchable_list::{SearchableListItem, SearchableVec};
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::{IndexPath, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, Entity, SharedString, Window};
use std::collections::BTreeMap;

/// One model to choose, or none.
#[derive(Clone)]
pub struct Choice<T = Option<AgentModel>> {
    model: T,
    label: SharedString,
    /// It shows, but cannot be chosen: two connections with one label list
    /// it, so the gateway could not tell which is meant.
    ambiguous: bool,
}

impl<T: Clone + PartialEq + 'static> SearchableListItem for Choice<T> {
    type Value = T;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.model
    }

    fn disabled(&self) -> bool {
        self.ambiguous
    }
}

pub type Models<T = Option<AgentModel>> = Entity<SelectState<SearchableVec<Choice<T>>>>;

/// `model` as an agent names it, marked if the connection it names is the main
/// profile's.
pub fn named(model: &AgentModel, snapshot: &Snapshot) -> String {
    let mut providers = snapshot.settings.providers.iter();
    let provider = providers.find(|p| Some(&p.label) == model.connection.as_ref());
    let name = model.to_string();
    provider.map_or(name.clone(), |provider| words::with_mark(provider, name))
}

/// What there is to choose, starting with `none`. A `current` model that no
/// connection lists now stays a choice.
fn choices(snapshot: &Snapshot, current: Option<&AgentModel>, none: &'static str) -> Vec<Choice> {
    let mut choices = vec![Choice {
        model: None,
        label: none.into(),
        ambiguous: false,
    }];
    let mut found: BTreeMap<AgentModel, usize> = BTreeMap::new();
    for (model, listing, provider) in AgentModel::listed(snapshot) {
        if let Some(at) = found.get(&model) {
            let choice = &mut choices[*at];
            choice.ambiguous = true;
            choice.label = format!(
                "{} on {} (two connections have this name)",
                listing.name, provider.label
            )
            .into();
            continue;
        }
        found.insert(model.clone(), choices.len());
        choices.push(Choice {
            model: Some(model),
            label: words::with_mark(provider, format!("{} on {}", listing.name, provider.label))
                .into(),
            ambiguous: false,
        });
    }
    if let Some(current) = current
        && !found.contains_key(current)
    {
        choices.push(Choice {
            model: Some(current.clone()),
            label: format!("{} (not listed now)", named(current, snapshot)).into(),
            ambiguous: false,
        });
    }
    choices
}

/// A menu of models that starts on `current`; `picked` hears each choice.
pub fn menu<V: 'static>(
    snapshot: &Snapshot,
    current: Option<&AgentModel>,
    none: &'static str,
    window: &mut Window,
    cx: &mut Context<V>,
    picked: impl Fn(&mut V, Option<AgentModel>, &mut Window, &mut Context<V>) + 'static,
) -> Models {
    let choices = choices(snapshot, current, none);
    let at = choices
        .iter()
        .position(|choice| choice.model.as_ref() == current);
    let state = cx.new(|cx| {
        SelectState::new(
            SearchableVec::new(choices),
            at.map(IndexPath::new),
            window,
            cx,
        )
        .searchable(true)
    });
    cx.subscribe_in(&state, window, move |view, _, event, window, cx| {
        let SelectEvent::Confirm(chosen) = event;
        picked(view, chosen.clone().flatten(), window, cx);
        cx.notify();
    })
    .detach();
    state
}

/// A menu of every model the connections list, by their keys, for a list of
/// them that grows: `picked` hears each one, and the menu goes back to its
/// `offer`.
pub fn adder<V: 'static>(
    snapshot: &Snapshot,
    offer: &'static str,
    window: &mut Window,
    cx: &mut Context<V>,
    picked: impl Fn(&mut V, ModelKey, &mut Context<V>) + 'static,
) -> Models<Option<ModelKey>> {
    let choice = |model, label| Choice {
        model,
        label,
        ambiguous: false,
    };
    let listed = AgentModel::listed(snapshot).map(|(_, listing, provider)| {
        let label = format!("{} on {}", listing.name, provider.label);
        let label = words::with_mark(provider, label);
        choice(Some(listing.key.clone()), label.into())
    });
    let choices: Vec<_> = std::iter::once(choice(None, offer.into()))
        .chain(listed)
        .collect();
    let state = cx.new(|cx| {
        let first = Some(IndexPath::new(0));
        SelectState::new(SearchableVec::new(choices), first, window, cx).searchable(true)
    });
    cx.subscribe_in(&state, window, move |view, menu, event, window, cx| {
        let SelectEvent::Confirm(chosen) = event;
        let Some(model) = chosen.clone().flatten() else {
            return;
        };
        picked(view, model, cx);
        let menu = menu.clone();
        window.defer(cx, move |window, cx| {
            menu.update(cx, |menu, cx| menu.set_selected_value(&None, window, cx));
        });
    })
    .detach();
    state
}

/// The menu, named `what`.
pub fn field<T: Clone + PartialEq + 'static>(what: &'static str, state: &Models<T>) -> AnyElement {
    ui::filled(
        what,
        Select::new(state)
            .small()
            .accessibility_label(what)
            .search_placeholder("Find a model"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample::Sample;

    #[test]
    fn a_model_that_cannot_be_told_apart_shows_but_cannot_be_chosen() {
        let mut snapshot = Sample::new().snapshot;
        let label = |choices: Vec<Choice>, at: usize| (choices[at].ambiguous, choices.len());
        let (ambiguous, count) = label(choices(&snapshot, None, "None"), 1);
        assert!(!ambiguous);
        let mut twin = snapshot.settings.providers[0].clone();
        twin.id = a206_core::Id::new_v4();
        let mut catalog = snapshot.catalogs[0].clone();
        catalog.provider = twin.id;
        snapshot.settings.providers.push(twin);
        snapshot.catalogs.push(catalog);
        assert_eq!(label(choices(&snapshot, None, "None"), 1), (true, count));
        // A model nothing lists any more stays a choice.
        let gone = AgentModel {
            model: a206_core::Id::new_v4().to_string(),
            connection: None,
        };
        let kept = choices(&snapshot, Some(&gone), "None");
        assert_eq!(kept.last().unwrap().model, Some(gone));
    }
    #[test]
    fn a_model_that_an_environment_does_not_secure_says_so() {
        let mut snapshot = Sample::new().snapshot;
        let key = snapshot.catalogs[0].models[0].key.clone();
        let named = |snapshot: &Snapshot| {
            let of = |(model, listing, _): (AgentModel, &a206_core::ModelInfo, _)| {
                (listing.key == key).then_some(model)
            };
            let model = AgentModel::listed(snapshot).find_map(of).unwrap();
            let offered = choices(snapshot, None, "None");
            let offered = offered.iter().find(|c| c.model.as_ref() == Some(&model));
            [
                crate::chat::composer::model_label(&key, snapshot),
                super::named(&model, snapshot),
                offered.unwrap().label.to_string(),
            ]
        };
        let marked = |names: [String; 3]| names.map(|name| name.ends_with(words::NOT_SECURED));
        assert_eq!(marked(named(&snapshot)), [false; 3]);
        let of = |provider: &&mut a206_core::ProviderConfig| provider.id == key.provider;
        let shared = snapshot.settings.providers.iter_mut().find(of);
        shared.unwrap().shared = true;
        assert_eq!(marked(named(&snapshot)), [true; 3]);
    }
}
