//! Choosing the vault entry that a connection sends as its key. A form holds
//! the entry's name, never the key.
use super::{Place, Vault, key, setup, unlock};
use crate::forms;
use crate::{terminal, ui};
use a206_core::messengers::IrcServer;
use a206_core::ssh_host::SshHost;
use a206_vault_channel::CredentialMeta;
use a206_vault_channel::panel::is_key_for;
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Div, Entity, SharedString, Window, div};

/// A form's choice of a vault entry.
pub struct KeyPick {
    /// What the form calls it.
    pub title: &'static str,
    vault: Entity<Vault>,
    chosen: Option<String>,
    /// The name as text, where this window cannot look into the vault.
    typed: Entity<InputState>,
}

/// What a key is for.
pub struct For<'a> {
    /// Where it is sent, as the vault writes an address; `None` until the
    /// form has a usable one.
    pub origin: Option<String>,
    /// Where else it is of use; a key that is not sent there still fits.
    pub also: Option<Also>,
    /// What a key that is added for it is called at first.
    pub label: &'a str,
    /// Whether it works without one.
    pub optional: bool,
}

/// A second address a key is of use to, and for what.
#[derive(Debug, Clone)]
pub struct Also {
    pub origin: String,
    pub what: &'static str,
}

/// A key that the vault takes only from the command line.
#[derive(Clone, Copy)]
struct ByCommand {
    kind: &'static str,
    title: &'static str,
    then: &'static str,
}

impl ByCommand {
    fn of(origin: &str) -> Option<Self> {
        match origin.split_once("://")?.0 {
            "ssh" => Some(Self {
                kind: "ssh-key",
                title: "Add an SSH key",
                then: "It makes a key that signs in to this server only, and shows the public half to add there.",
            }),
            "irc" | "ircs" => Some(Self {
                kind: "token",
                title: "Add an IRC password",
                then: "It asks for the password of the registered nickname, and sends it to this server only.",
            }),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Pick {
    Nothing,
    Entry(String),
    Add,
}

/// Where the scheme, host and port of `address` are sent a key, as the vault
/// writes it.
pub fn origin(address: &str) -> Option<String> {
    if let Ok(server) = SshHost::parse(address.trim()) {
        return Some(server.origin());
    }
    if let Ok(server) = IrcServer::parse(address.trim()) {
        return Some(server.origin());
    }
    let url = a206_core::providers::base_url(address.trim()).ok()?;
    Some(url.origin().ascii_serialization())
}

impl KeyPick {
    pub fn new<V: 'static>(
        vault: &Entity<Vault>,
        chosen: Option<String>,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> Self {
        cx.observe(vault, |_, _, cx| cx.notify()).detach();
        let chosen = chosen.filter(|name| !name.is_empty());
        let written = chosen.clone().unwrap_or_default();
        Self {
            title: "Key",
            vault: vault.clone(),
            chosen,
            typed: forms::line(written, "Name of a vault entry", window, cx),
        }
    }

    fn reaches(&self, cx: &App) -> bool {
        matches!(self.vault.read(cx).place, Place::Here(_))
    }

    /// The name of the chosen entry.
    pub fn name(&self, cx: &App) -> Option<String> {
        if self.reaches(cx) {
            return self.chosen.clone();
        }
        Some(forms::written(&self.typed, cx)).filter(|name| !name.is_empty())
    }

    pub fn clear(&mut self, window: &mut Window, cx: &mut App) {
        self.chosen = None;
        self.typed
            .update(cx, |typed, cx| typed.set_value("", window, cx));
    }

    /// The field of the form that holds the choice at `at`.
    pub fn field<V: 'static>(
        &self,
        at: fn(&mut V) -> &mut Self,
        what: &For<'_>,
        cx: &mut Context<V>,
    ) -> Div {
        if !self.reaches(cx) {
            let hint = "The name of an entry in the vault on the gateway’s computer. Never the key itself.";
            return forms::line_field(self.title, Some(hint), &self.typed, cx);
        }
        let vault = self.vault.read(cx);
        let status = vault.status.as_ref();
        let (exists, unlocked) = status.map_or((true, false), |s| (s.exists, s.unlocked));
        if !unlocked {
            let (opens, name) = (self.vault.clone(), self.chosen.clone());
            let verb = if exists {
                "Unlock the vault…"
            } else {
                "Set up the vault…"
            };
            let control = div()
                .flex()
                .items_center()
                .gap_2()
                .text_sm()
                .child(name.unwrap_or_else(|| "None".to_owned()))
                .child(ui::button(
                    "key",
                    verb,
                    ButtonVariant::Secondary,
                    true,
                    move |_, window, cx| {
                        if exists {
                            unlock::open(&opens, None, window, cx);
                        } else {
                            setup::create(&opens, window, cx);
                        }
                    },
                ));
            return forms::field(self.title, None, control, cx);
        }
        self.menu(at, what, cx)
    }

    fn menu<V: 'static>(
        &self,
        at: fn(&mut V) -> &mut Self,
        what: &For<'_>,
        cx: &mut Context<V>,
    ) -> Div {
        let all = self.vault.read(cx).credentials.clone().unwrap_or_default();
        let origin = what.origin.clone();
        let fits = |meta: &CredentialMeta| {
            let origin = origin.as_deref();
            origin.is_some_and(|origin| is_key_for(meta, origin))
        };
        let mut options: Vec<(Pick, SharedString)> = Vec::new();
        if what.optional {
            options.push((Pick::Nothing, "None".into()));
        }
        for entry in all.entries.iter().filter(|entry| fits(&entry.meta)) {
            options.push((
                Pick::Entry(entry.name.clone()),
                entry.meta.label.clone().into(),
            ));
        }
        // One that does not fit stays, with why.
        let mut warning = None;
        if let Some(name) = &self.chosen {
            let entry = all.get(name);
            if !entry.is_some_and(|entry| fits(&entry.meta)) {
                let label = entry.map_or(name, |entry| &entry.meta.label);
                options.push((Pick::Entry(name.clone()), label.clone().into()));
                warning = match (entry, &origin) {
                    (None, _) => Some(format!("The vault has no entry named {name}.")),
                    (Some(entry), _) if entry.meta.disabled => {
                        Some("It is turned off in the vault.".to_owned())
                    }
                    (Some(_), Some(origin)) => {
                        Some(format!("The vault does not send it to {origin}."))
                    }
                    (Some(_), None) => None,
                };
            } else if let (Some(entry), Some(also)) = (entry, &what.also)
                && !is_key_for(&entry.meta, &also.origin)
            {
                let Also { origin, what } = also;
                warning = Some(format!(
                    "The vault does not send it to {origin}, which {what} need. Change that in Vault & security."
                ));
            }
        }
        let by_command = origin.as_deref().and_then(ByCommand::of);
        if by_command.is_some() {
            options.push((Pick::Add, "How to add a key…".into()));
        } else if origin.is_some() {
            options.push((Pick::Add, "Add a key…".into()));
        }
        let current = match &self.chosen {
            Some(name) => Pick::Entry(name.clone()),
            None => Pick::Nothing,
        };
        let (view, vault) = (cx.entity().downgrade(), self.vault.clone());
        let label = what.label.to_owned();
        let run = by_command.zip(origin.as_ref()).map(|(add, server)| {
            let root = match &vault.read(cx).place {
                Place::Here(broker) => broker.root(),
                Place::There | Place::Nowhere => None,
            };
            let kind = add.kind;
            let action = format!("vault add NAME --kind {kind} --destination {server}");
            (add, terminal::command(root, &action))
        });
        let destinations: Vec<_> = origin
            .iter()
            .chain(what.also.as_ref().map(|also| &also.origin))
            .cloned()
            .collect();
        let destinations = destinations.join("\n");
        let control = ui::choice(self.title, &current, options, move |pick, window, cx| {
            let view = view.clone();
            let choose = move |name: Option<String>, cx: &mut App| {
                view.update(cx, |view, cx| {
                    at(view).chosen = name;
                    cx.notify();
                })
                .ok();
            };
            match pick {
                Pick::Nothing => choose(None, cx),
                Pick::Entry(name) => choose(Some(name), cx),
                Pick::Add => {
                    if let Some((add, run)) = run.clone() {
                        let shown = terminal::show(add.title, run, add.then, window, cx);
                        // What they added there is offered here.
                        let vault = vault.downgrade();
                        if let Some(shown) = shown.upgrade() {
                            cx.observe_release(&shown, move |_, cx| {
                                vault.update(cx, Vault::read_credentials).ok();
                            })
                            .detach();
                        }
                        return;
                    }
                    let start = key::Start {
                        label: label.clone(),
                        destinations: destinations.clone(),
                    };
                    key::open_for(
                        &vault,
                        start,
                        move |name, cx| choose(Some(name), cx),
                        window,
                        cx,
                    );
                }
            }
        });
        let hint = warning.unwrap_or_else(|| {
            match &what.origin {
                Some(_) if by_command.is_some() => {
                    "It stays in the vault, which signs in to that server with it."
                }
                Some(_) => "It stays in the vault, which sends it only to that address.",
                None => "Write the address first.",
            }
            .to_owned()
        });
        let control = div().flex().child(control);
        forms::field_with(self.title.into(), Some(hint.into()), control, cx)
    }
}
