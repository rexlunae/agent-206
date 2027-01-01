//! One credential in a dialog: what it is for, whose it is and who may use
//! it. Its value shows for a minute once the user confirmed it is them.
use super::leases::{self, Leases, Of};
use super::{Ask, Credential, Credentials, Vault, access, act, change, confirmed, rules, secret};
use crate::gateway::{self, Fresh, agent_name, keep_fresh};
use crate::pages::Shell;
use crate::ui::{self, Tone};
use a206_core::{Agents, Command, ErrorReport};
use a206_runtime::vault::own::{self, Part};
use a206_vault_channel::panel::{ListDraft, kind_words, level_words, policy_words, unexpected};
use a206_vault_channel::{CredentialOrigin, Reply, Request};
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Div, Entity, SharedString, Task, Window, div, px};
use std::rc::Rc;
use std::time::Duration;

/// How long a value stays on the screen.
const SHOWN_FOR: Duration = Duration::from_secs(60);

pub fn open(shell: &Shell, name: String, window: &mut Window, cx: &mut App) {
    let vault = &shell.vault;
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
            if !vault.read(cx).is_unlocked() {
                this.hide();
            }
            cx.notify();
        })
        .detach();
        cx.observe(&gateway, |_, _, cx| cx.notify()).detach();
        let of = Of::Credential(name.clone());
        let mut view = Details {
            vault: vault.clone(),
            lent: cx.new(|cx| Leases::new(shell.clone(), of, cx)),
            name,
            seen: vault.read(cx).credentials.clone(),
            list: None,
            unread: None,
            agents: Fresh::default(),
            value: Value::Hidden,
            showing: None,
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
    /// What agents lent each other of it.
    lent: Entity<Leases>,
    value: Value,
    /// Shows the value, and hides it again.
    showing: Option<Task<()>>,
}

/// What the dialog holds of the credential's value.
enum Value {
    Hidden,
    /// The vault is asked for it.
    Asked,
    Shown(Vec<Part>),
    Refused(ErrorReport),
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

    fn hide(&mut self) {
        self.value = Value::Hidden;
        self.showing = None;
    }

    /// Show the value for a while, once the user confirmed it is them.
    fn reveal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(broker) = self.vault.read(cx).broker() else {
            return;
        };
        let (vault, name) = (self.vault.downgrade(), self.name.clone());
        self.value = Value::Asked;
        self.showing = Some(cx.spawn_in(window, async move |this, cx| {
            let ask = || broker.own(own::Ask::Reveal(name.clone()));
            let answer = confirmed(&vault, "Showing a credential’s value", ask, cx).await;
            let value = match answer {
                Some(Ok(own::Answer::Value(parts))) => Value::Shown(parts),
                Some(Ok(_)) => Value::Refused(unexpected().report),
                Some(Err(failure)) => Value::Refused(failure.report),
                None => Value::Hidden,
            };
            let shown = matches!(value, Value::Shown(_));
            let show = |this: &mut Self, cx: &mut Context<Self>| {
                this.value = value;
                cx.notify();
            };
            if this.update(cx, show).is_err() || !shown {
                return;
            }
            cx.background_executor().timer(SHOWN_FOR).await;
            this.update(cx, |this, cx| {
                this.value = Value::Hidden;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn value(&self, cx: &mut Context<Self>) -> Div {
        let reveal = |label, enabled, cx: &mut Context<Self>| {
            ui::button(
                "credential",
                label,
                ButtonVariant::Secondary,
                enabled,
                cx.listener(|this, _, window, cx| this.reveal(window, cx)),
            )
        };
        match &self.value {
            Value::Hidden => div().child(reveal("Show…", true, cx)),
            Value::Asked => div().child(reveal("Show…", false, cx)),
            Value::Refused(report) => div()
                .flex()
                .flex_col()
                .items_start()
                .gap_2()
                .child(ui::problem("Not shown", report, cx))
                .child(reveal("Show…", true, cx)),
            Value::Shown(parts) => {
                let mut column = div().w_full().flex().flex_col().gap_2();
                for (at, part) in parts.iter().enumerate() {
                    column = column.child(self.part(at, part, parts.len() > 1, cx));
                }
                let hide = ui::button(
                    "credential",
                    "Hide",
                    ButtonVariant::Ghost,
                    true,
                    cx.listener(|this, _, _, cx| {
                        this.hide();
                        cx.notify();
                    }),
                );
                column.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(hide)
                        .child(ui::small("Hides by itself after a minute", cx)),
                )
            }
        }
    }

    /// One part of the value, with its name where there are several.
    fn part(&self, at: usize, part: &Part, named: bool, cx: &mut Context<Self>) -> Div {
        let label = part.label.clone();
        let copy = ui::button(
            format!("credential-{at}"),
            format!("Copy {}", label.to_lowercase()),
            ButtonVariant::Ghost,
            true,
            cx.listener(move |this, _, _, cx| {
                if let Value::Shown(parts) = &this.value
                    && let Some(part) = parts.get(at)
                {
                    secret::copy(&part.secret, cx);
                }
            }),
        );
        let text = div()
            .id(SharedString::from(format!("credential-value-{at}")))
            .debug_selector(move || format!("value:{label}"))
            .flex_1()
            .min_w_0()
            .max_h(px(160.))
            .overflow_y_scroll()
            .child(ui::code(part.secret.expose().to_owned(), cx));
        let row = div().flex().items_start().gap_2().child(text).child(copy);
        div()
            .flex()
            .flex_col()
            .children(named.then(|| ui::small(part.label.clone(), cx)))
            .child(row)
    }

    /// Whose the credential is: the user's or an agent's, to change.
    fn owner(&self, credential: &Credential, cx: &mut Context<Self>) -> Div {
        let known = self.agents.value.as_ref();
        let owner = credential.origin.owner.clone();
        let agents = known.iter().flat_map(|known| &known.agents);
        let mut owners: Vec<(Option<String>, SharedString)> = vec![(None, "You".into())];
        owners.extend(agents.map(|agent| (Some(agent.id.clone()), agent.name.clone().into())));
        if !owners.iter().any(|(id, _)| *id == owner) {
            // Its owner is gone, or the agents are not read yet.
            let name = agent_name(owner.as_deref().unwrap_or_default(), known);
            owners.push((owner.clone(), name));
        }
        let (this, label) = (cx.entity().downgrade(), credential.meta.label.clone());
        let names = owners.clone();
        let choice = ui::choice("Owner", &owner, owners, move |to, window, cx| {
            let give = this.clone();
            let Some(agent) = &to else {
                give.update(cx, |this, cx| this.give(None, window, cx)).ok();
                return;
            };
            let named = names.iter().find(|(id, _)| *id == to);
            let name = named.map_or_else(|| agent.clone().into(), |(_, name)| name.clone());
            ui::confirm(
                format!("Give {label} to {name}?"),
                "The agent may then use it and lend it, change where it is sent, and delete it. It never sees the value.",
                "Give",
                window,
                cx,
                move |window, cx| {
                    give.update(cx, |this, cx| this.give(to.clone(), window, cx))
                        .ok();
                },
            );
        });
        div().flex().child(choice)
    }

    fn give(&mut self, owner: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let ask = Ask::Own(own::Ask::Give {
            credential: self.name.clone(),
            owner,
        });
        act(
            &self.vault,
            "Changing a credential’s owner",
            ask,
            window,
            cx,
        );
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
        let stored = CredentialOrigin {
            owner: None,
            ..credential.origin.clone()
        };
        let facts = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(ui::field_row("Name", mono(&self.name), cx))
            .child(ui::field_row("Kind", kind_words(meta.kind), cx))
            .child(ui::field_row("Value", self.value(cx), cx))
            .child(ui::field_row("Owner", self.owner(credential, cx), cx))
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
            .children(stored.words().map(|text| ui::field_row("Origin", text, cx)));
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(facts)
            .children(leases::any(&self.lent, cx))
            .child(self.actions(credential, cx))
    }
}
