//! Adding an API key or token to the vault.
use super::{Ask, Kind, SecretLine, Vault, save};
use crate::forms::{self, Form, Saving};
use crate::ui;
use a206_core::lines;
use a206_core::profiles::id_for;
use a206_vault_channel::{CREDENTIALS_SCHEMA_VERSION, Request, Secret};
use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, Window};
use std::rc::Rc;

/// What hears the name of a key that was added.
type Added = Rc<dyn Fn(String, &mut App)>;

/// What a key that is added starts as.
#[derive(Default)]
pub struct Start {
    pub label: String,
    /// Where it may be sent, an address a line.
    pub destinations: String,
}

pub fn open(vault: &Entity<Vault>, window: &mut Window, cx: &mut App) {
    open_for(vault, Start::default(), |_, _| {}, window, cx);
}

/// Add a key that starts as `start`; `added` gets its name.
pub fn open_for(
    vault: &Entity<Vault>,
    start: Start,
    added: impl Fn(String, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let labelled = !start.label.is_empty();
    let form = cx.new(|cx| KeyForm {
        vault: vault.clone(),
        label: forms::line(start.label, "OpenRouter key", window, cx),
        key: SecretLine::new(Kind::Key, window, cx),
        destinations: forms::text(start.destinations, 1, window, cx),
        name: forms::line("", "openrouter-key", window, cx),
        added: Rc::new(added),
        saving: Saving::default(),
    });
    forms::open("Add a key", 480., form.clone(), window, cx);
    if labelled {
        // Only the key is left to write.
        form.update(cx, |form, cx| form.key.focus(window, cx));
    }
}

struct KeyForm {
    vault: Entity<Vault>,
    label: Entity<InputState>,
    key: SecretLine,
    destinations: Entity<TextareaState>,
    name: Entity<InputState>,
    added: Added,
    saving: Saving,
}

impl KeyForm {
    /// A name after `label` that no entry has yet.
    fn free_name(&self, label: &str, cx: &App) -> String {
        let entries = self.vault.read(cx).credentials.as_ref();
        forms::free_name(&id_for(label), |name| {
            entries.is_some_and(|all| all.get(name).is_some())
        })
    }
}

impl Form for KeyForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        let destinations = forms::written_text(&self.destinations, cx);
        forms::lacking([
            (!forms::written(&self.label, cx).is_empty(), "a label"),
            (!self.key.is_empty(cx), "the key"),
            (!destinations.is_empty(), "where it may be sent"),
        ])
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let label = forms::written(&self.label, cx);
        let mut name = forms::written(&self.name, cx);
        if name.is_empty() {
            name = self.free_name(&label, cx);
        }
        let destinations = lines::plain(&forms::written_text(&self.destinations, cx));
        let value = self.key.take(window, cx);
        let named = name.clone();
        let ask = Ask::of(move || Request::AddApiKey {
            version: CREDENTIALS_SCHEMA_VERSION,
            name: name.clone(),
            label: label.clone(),
            destinations: destinations.clone(),
            value: Secret::new(value.expose().to_owned()),
        });
        let vault = self.vault.clone();
        save(
            self,
            &vault,
            "Adding a key",
            ask,
            window,
            cx,
            move |form, _, _, cx| {
                // Once this form is free: what hears it may read it.
                let added = form.added.clone();
                cx.defer(move |cx| added(named, cx));
            },
        );
    }
}

impl Render for KeyForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        forms::fields()
            .child(forms::line_field("Label", None, &self.label, cx))
            .child(self.key.field("Key", None, cx))
            .child(forms::text_field(
                "May be sent to",
                Some("Addresses such as https://openrouter.ai, one a line. The vault sends the key nowhere else."),
                &self.destinations,
                cx,
            ))
            .child(forms::line_field(
                "Name",
                Some("How settings refer to it. Made from the label when left empty."),
                &self.name,
                cx,
            ))
            .child(ui::small("Agents ask you before each use. You can change that afterwards.", cx))
            .child(forms::footer(self, "Add", cx))
    }
}
