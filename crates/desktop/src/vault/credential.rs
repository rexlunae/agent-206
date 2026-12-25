//! One credential in a dialog: what it is for and who may use it. Its value
//! is never shown.
use super::{Ask, Credential, Credentials, Vault, access, act, change, rules};
use crate::gateway::{self, Fresh, agent_name, keep_fresh};
use crate::ui::{self, Tone};
use a206_core::{Agents, Command, ErrorReport};
use a206_vault_channel::panel::{ListDraft, kind_words, level_words, policy_words, unexpected};
use a206_vault_channel::{Reply, Request};
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Div, Entity, SharedString, Window, div};
use std::rc::Rc;

pub fn open(vault: &Entity<Vault>, name: String, window: &mut Window, cx: &mut App) {
    let credentials = vault.read(cx).credentials.clone();
    let label = credentials.and_then(|all| Some(all.get(&name)?.meta.label.clone()));
    let title = SharedString::from(label.unwrap_or_else(|| name.clone()));
    let gateway = vault.read(cx).gateway.clone();
    let view = cx.new(|cx| {
        // Whatever changed the credential may have changed the list.
        cx.observe_in(vault, window, |this: &mut Details, vault, window, cx| {
            let shown = vault.read(cx).credentials.clone();
            let same = match (&shown, &this.seen) {
                (Some(shown), Some(seen)) => Rc::ptr_eq(shown, seen),
                (shown, seen) => shown.is_none() && seen.is_none(),
            };
            if !same {
                this.seen = shown;
                this.read_list(window, cx);
            }
            cx.notify();
        })
        .detach();
        cx.observe(&gateway, |_, _, cx| cx.notify()).detach();
        let mut view = Details {
            vault: vault.clone(),
            name,
            seen: vault.read(cx).credentials.clone(),
            list: None,
            unread: None,
            agents: Fresh::default(),
        };
        view.read_list(window, cx);
        view
    });
    ui::show(move |_| title.clone(), 560., view, window, cx);
}

struct Details {
    vault: Entity<Vault>,
    name: String,
    /// The answer about the vault's credentials that is shown.
    seen: Option<Rc<Credentials>>,
    /// Which agents hold it.
    list: Option<ListDraft>,
    unread: Option<ErrorReport>,
    agents: Fresh<Agents>,
}

impl Details {
    fn read_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(broker) = self.vault.read(cx).broker() else {
            return;
        };
        let name = self.name.clone();
        cx.spawn_in(window, async move |this, cx| {
            let answer = broker.call(Request::AgentList { name }).await;
            this.update(cx, |this, cx| {
                (this.list, this.unread) = match answer {
                    Ok(Reply::AgentList {
                        incarnation,
                        agents,
                    }) => (Some(ListDraft::new(incarnation, agents)), None),
                    Ok(_) => (None, Some(unexpected().report)),
                    Err(failure) => (None, Some(failure.report)),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn holders(&self, cx: &App) -> Div {
        let Some(list) = &self.list else {
            return match &self.unread {
                Some(report) => ui::problem("Not read", report, cx),
                None => ui::muted("Reading…", cx),
            };
        };
        if list.agents.is_empty() {
            return ui::muted("None", cx);
        }
        let known = self.agents.value.as_ref();
        let holders = list.agents.iter().map(|(id, entry)| {
            let name = agent_name(id, known);
            let level = match entry.disabled {
                None => level_words(entry.level),
                Some(_) => "Off",
            };
            SharedString::from(format!("{name}: {level}"))
        });
        ui::chips(holders, Tone::Info, cx)
    }

    fn actions(&self, credential: &Credential, cx: &mut Context<Self>) -> Div {
        let (ruled, listed) = (credential.clone(), credential.clone());
        let (name, label) = (self.name.clone(), credential.meta.label.clone());
        div()
            .flex()
            .gap_2()
            .child(ui::button(
                "credential",
                "Rules…",
                ButtonVariant::Secondary,
                true,
                cx.listener(move |this, _, window, cx| {
                    rules::open(&this.vault, &ruled, window, cx)
                }),
            ))
            .child(ui::button(
                "credential",
                "Agents…",
                ButtonVariant::Secondary,
                self.list.is_some(),
                cx.listener(move |this, _, window, cx| {
                    if let Some(list) = this.list.clone() {
                        access::open(&this.vault, &listed, list, window, cx);
                    }
                }),
            ))
            .child(ui::button(
                "credential",
                "Delete…",
                ButtonVariant::Ghost,
                true,
                cx.listener(move |_, _, window, cx| {
                    let (this, name) = (cx.entity().downgrade(), name.clone());
                    ui::confirm(
                        format!("Delete {label}?"),
                        "What uses it stops working. It cannot be brought back.",
                        "Delete",
                        window,
                        cx,
                        move |window, cx| {
                            this.update(cx, |this, cx| this.delete(name.clone(), window, cx))
                                .ok();
                        },
                    );
                }),
            ))
    }

    fn delete(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let vault = self.vault.clone();
        let doing = "Deleting a credential";
        let ask = Ask::of(move || Request::DeleteCredential { name: name.clone() });
        change(
            &vault,
            doing,
            ask,
            window,
            cx,
            move |this, answer, window, cx| match answer {
                Some(Ok(_)) => window.close_dialog(cx),
                Some(Err(failure)) => this
                    .vault
                    .update(cx, |vault, cx| vault.tell(doing, failure.report, cx)),
                None => {}
            },
        );
    }
}

/// The switch that turns a credential off without deleting it.
pub fn switch(
    vault: &Entity<Vault>,
    credential: &Credential,
    cx: &App,
) -> impl IntoElement + use<> {
    let enabled = !vault.read(cx).busy;
    let (vault, name) = (vault.clone(), credential.name.clone());
    ui::switch(
        format!("Use {}", credential.meta.label),
        !credential.meta.disabled,
        enabled,
        move |on, window, cx| {
            let (name, disabled) = (name.clone(), !*on);
            let doing = if disabled {
                "Turning a credential off"
            } else {
                "Turning a credential on"
            };
            let ask = Ask::of(move || Request::SetCredentialDisabled {
                name: name.clone(),
                disabled,
            });
            act(&vault, doing, ask, window, cx);
        },
    )
}

impl Render for Details {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let vault = self.vault.read(cx);
        let gateway = vault.gateway.clone();
        let credentials = vault.credentials.clone();
        keep_fresh(
            self,
            &gateway,
            |view| &mut view.agents,
            |_| Command::Agents,
            gateway::agents,
            cx,
        );
        let Some(credential) = credentials.as_ref().and_then(|all| all.get(&self.name)) else {
            return div().child(ui::muted("The vault no longer shows it.", cx));
        };
        let meta = &credential.meta;
        let mono = |text: &str| {
            div()
                .font_family(ui::mono(cx))
                .text_xs()
                .child(SharedString::from(text.to_owned()))
        };
        let to = if meta.destinations.is_empty() {
            ui::muted("Nowhere", cx)
        } else {
            let to = meta.destinations.iter().map(|to| mono(to));
            div().flex().flex_col().gap_1().children(to)
        };
        let facts = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(ui::field_row("Name", mono(&self.name), cx))
            .child(ui::field_row("Kind", kind_words(meta.kind), cx))
            .child(ui::field_row(
                "On",
                div().flex().child(switch(&self.vault, credential, cx)),
                cx,
            ))
            .child(ui::field_row(
                "Agents may use it",
                policy_words(&meta.policy),
                cx,
            ))
            .child(ui::field_row("May be sent to", to, cx))
            .child(ui::field_row("Agents that hold it", self.holders(cx), cx))
            .children(
                meta.description
                    .clone()
                    .map(|text| ui::field_row("Description", text, cx)),
            )
            .children(
                credential
                    .origin
                    .words()
                    .map(|text| ui::field_row("Origin", text, cx)),
            );
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(facts)
            .child(self.actions(credential, cx))
    }
}
