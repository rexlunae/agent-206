//! Which agents hold a credential, and what each may do with it.
use super::{Ask, Credential, Vault, save};
use crate::forms::{self, Form, Saving};
use crate::gateway::{self, Fresh, agent_name, keep_fresh};
use crate::ui::{self, Tone};
use a206_core::{Agents, Command};
use a206_vault_channel::panel::{LEVELS, ListDraft, entry_words, level_words, list_changes};
use a206_vault_channel::{AgentEntry, AgentLevel, Request, panel_carries};
use future_css_gpui::components::ButtonVariant;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Div, Entity, SharedString, Window, div};
use std::collections::BTreeSet;

/// Open the form that changes the list `draft` was read from.
pub fn open(
    vault: &Entity<Vault>,
    credential: &Credential,
    draft: ListDraft,
    window: &mut Window,
    cx: &mut App,
) {
    let title = format!("Agents that hold {}", credential.meta.label);
    let gateway = vault.read(cx).gateway.clone();
    let form = cx.new(|cx| {
        cx.observe(&gateway, |_, _, cx| cx.notify()).detach();
        AccessForm {
            vault: vault.clone(),
            name: credential.name.clone(),
            draft,
            agents: Fresh::default(),
            saving: Saving::default(),
        }
    });
    forms::open(title, 560., form, window, cx);
}

struct AccessForm {
    vault: Entity<Vault>,
    name: String,
    draft: ListDraft,
    /// The gateway's agents, to add and to name.
    agents: Fresh<Agents>,
    saving: Saving,
}

impl AccessForm {
    fn row(&self, id: &str, entry: &AgentEntry, cx: &mut Context<Self>) -> Div {
        let name = agent_name(id, self.agents.value.as_ref());
        let this = cx.entity().downgrade();
        let (set, turned) = (this.clone(), id.to_owned());
        let level = ui::choice(
            format!("{name}: may"),
            &entry.level,
            LEVELS
                .map(|level| (level, level_words(level).into()))
                .into(),
            move |level: AgentLevel, _, cx| {
                set.update(cx, |form, cx| {
                    form.draft.set_level(&turned, level);
                    cx.notify();
                })
                .ok();
            },
        );
        let switched = id.to_owned();
        let on = ui::switch(
            format!("{name}: on"),
            entry.disabled.is_none(),
            true,
            move |_, _, cx| {
                this.update(cx, |form, cx| {
                    form.draft.switch(&switched);
                    cx.notify();
                })
                .ok();
            },
        );
        let removed = id.to_owned();
        let remove = ui::button(
            format!("remove-{id}"),
            "Remove",
            ButtonVariant::Ghost,
            true,
            cx.listener(move |form, _, _, cx| {
                form.draft.remove(&removed);
                cx.notify();
            }),
        );
        let off = entry.disabled.as_ref().map(|_| entry_words(entry));
        div()
            .flex()
            .items_center()
            .gap_2()
            .text_sm()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(ui::clipped(name))
                    .children(off.map(|off| ui::small(off, cx))),
            )
            .child(level)
            .child(on)
            .child(remove)
    }

    /// A menu of the agents that do not hold it yet.
    fn add(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.entity().downgrade();
        let agents = self.agents.value.iter().flat_map(|agents| &agents.agents);
        let others: Vec<(String, SharedString)> = agents
            .filter(|agent| !self.draft.agents.contains_key(&agent.id))
            .map(|agent| (agent.id.clone(), agent.name.clone().into()))
            .collect();
        let row = div().flex().items_center().gap_2();
        match (&self.agents.value, &self.agents.failure) {
            (None, Some(report)) => row.child(ui::problem("Agents not read", report, cx)),
            (None, None) => row.child(ui::small("Reading the agents…", cx)),
            (Some(_), _) if others.is_empty() => row.child(ui::small("Every agent is listed.", cx)),
            (Some(_), _) => row.child(ui::several(
                "Add agents",
                "Add agents…",
                &BTreeSet::new(),
                others,
                move |picked, _, cx| {
                    this.update(cx, |form, cx| {
                        form.draft.add(picked, AgentLevel::Use);
                        cx.notify();
                    })
                    .ok();
                },
            )),
        }
    }
}

impl Form for AccessForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, _cx: &App) -> Vec<&'static str> {
        forms::lacking([
            (self.draft.is_changed(), "a change"),
            // `agent206 vault agents` takes a longer one.
            (panel_carries(&self.draft.agents), "a shorter list"),
        ])
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (name, draft) = (self.name.clone(), self.draft.clone());
        let ask = Ask::of(move || Request::SetAgentList {
            name: name.clone(),
            incarnation: draft.incarnation.clone(),
            expected: draft.read.clone(),
            agents: draft.agents.clone(),
        });
        let vault = self.vault.clone();
        save(
            self,
            &vault,
            "Changing who holds a credential",
            ask,
            window,
            cx,
            |_, _, _, _| {},
        );
    }
}

impl Render for AccessForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let gateway = self.vault.read(cx).gateway.clone();
        keep_fresh(
            self,
            &gateway,
            |form| &mut form.agents,
            |_| Command::Agents,
            gateway::agents,
            cx,
        );
        let entries: Vec<_> = self.draft.agents.clone().into_iter().collect();
        let mut list = div().flex().flex_col().gap_2();
        if entries.is_empty() {
            list = list.child(ui::muted("No agent holds it.", cx));
        }
        for (id, entry) in &entries {
            list = list.child(self.row(id, entry, cx));
        }
        let changes = list_changes(&self.draft.read, &self.draft.agents);
        let changes = changes.into_iter().map(SharedString::from);
        forms::fields()
            .child(list)
            .child(self.add(cx))
            .child(ui::small(
                "“Lease only” means while another agent lends it for a ticket. Turning an agent off or removing it also ends what it lent.",
                cx,
            ))
            .children(self.draft.is_changed().then(|| ui::chips(changes, Tone::Info, cx)))
            .child(forms::footer(self, "Save", cx))
    }
}
