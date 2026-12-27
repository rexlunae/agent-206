//! What agents lent each other: a credential, for one ticket and a while.
//! Vault & security shows it all; a credential, an agent and a ticket show
//! their own; and the Inbox shows what waits for the user's approval.
use super::{Ask, Vault, act};
use crate::gateway::{self, Fresh, agent_name, keep_fresh};
use crate::pages::Shell;
use crate::tickets;
use crate::ui::{self, Colors, Pressable as _, Tone};
use crate::waiting::{actions, card};
use a206_core::scheduled::show_time;
use a206_core::words::sentence_case;
use a206_core::{Agents, Command, Id, Reply};
use a206_runtime::vault::own::{self, Lease, LeaseState};
use future_css_gpui::IconName;
use future_css_gpui::components::ButtonVariant;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, ClickEvent, Context, Div, Entity, SharedString, Window, div};
use jiff::tz::TimeZone;
use std::collections::BTreeMap;

/// Which of them a view shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Of {
    /// Every one, and those that ended lately.
    All,
    /// Those the user has yet to approve.
    Waiting,
    Credential(String),
    /// Those the agent gave or got.
    Agent(String),
    Ticket(Id),
    /// This one, and what can be done about it.
    One(Id),
}

impl Of {
    fn has(&self, lease: &Lease, now: u64) -> bool {
        let terms = &lease.terms;
        match self {
            Self::All => true,
            Self::Waiting => waits(lease, now),
            Self::Credential(name) => terms.credential == *name && lease.is_open(now),
            Self::Agent(id) => {
                (lease.lender == *id || terms.recipient == *id) && lease.is_open(now)
            }
            Self::Ticket(id) => terms.ticket == *id && lease.is_open(now),
            Self::One(id) => lease.id == *id,
        }
    }
}

/// Whether the user has yet to approve or refuse it.
pub fn waits(lease: &Lease, now: u64) -> bool {
    lease.state == LeaseState::Pending && lease.is_open(now)
}

pub struct Leases {
    shell: Shell,
    of: Of,
    agents: Fresh<Agents>,
    /// What the tickets they are for are called, once read.
    tickets: BTreeMap<Id, Option<SharedString>>,
    /// Those that ended show too.
    ended: bool,
}

impl Leases {
    pub fn new(shell: Shell, of: Of, cx: &mut Context<Self>) -> Self {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        cx.observe(&shell.vault, |_, _, cx| cx.notify()).detach();
        Self {
            shell,
            of,
            agents: Fresh::default(),
            tickets: BTreeMap::new(),
            ended: false,
        }
    }

    /// What the view shows, those that wait first and then the newest.
    fn shown(&self, now: u64, cx: &App) -> Vec<Lease> {
        let vault = self.shell.vault.read(cx);
        let mut shown: Vec<_> = vault
            .leases()
            .iter()
            .filter(|lease| self.of.has(lease, now))
            .cloned()
            .collect();
        shown.sort_by_key(|lease| (!waits(lease, now), std::cmp::Reverse(lease.made_at)));
        shown
    }

    /// Read what the agents and tickets that `shown` names are called.
    fn name(&mut self, shown: &[Lease], cx: &mut Context<Self>) {
        let gateway = self.shell.gateway.clone();
        if shown.is_empty() || !gateway.read(cx).ready() {
            return;
        }
        keep_fresh(
            self,
            &gateway,
            |this| &mut this.agents,
            |_| Command::Agents,
            gateway::agents,
            cx,
        );
        for id in shown.iter().map(|lease| lease.terms.ticket) {
            if self.tickets.contains_key(&id) {
                continue;
            }
            self.tickets.insert(id, None);
            let read = Command::Ticket { id };
            gateway::read(&gateway, read, cx, move |this, reply, _| {
                // The one it is for may be gone; the lease is still shown.
                if let Ok(Reply::Ticket(view)) = reply {
                    let words = tickets::called(&view.ticket.key, &view.ticket.title);
                    this.tickets.insert(id, Some(words));
                }
            });
        }
    }

    fn agent(&self, id: &str) -> SharedString {
        agent_name(id, self.agents.value.as_ref())
    }

    fn ticket(&self, id: Id) -> SharedString {
        let known = self.tickets.get(&id).cloned().flatten();
        known.unwrap_or_else(|| "A ticket".into())
    }

    /// Everything the user goes by to approve it (AUTH-086).
    fn facts(&self, lease: &Lease, cx: &App) -> Div {
        let terms = &lease.terms;
        let (shell, ticket) = (self.shell.clone(), terms.ticket);
        let opens = div()
            .id(SharedString::from(format!("lease-ticket-{}", lease.id)))
            .debug_selector(|| "Open ticket".to_owned())
            .pressable(cx)
            .text_color(Colors::of(cx).accent_text)
            .truncate()
            .child(self.ticket(ticket))
            .on_click(move |_: &ClickEvent, window, cx| {
                tickets::dialog::open(&shell, ticket, window, cx);
            });
        let to = terms
            .destinations
            .iter()
            .map(|to| div().font_family(ui::mono(cx)).text_xs().child(to.clone()));
        let until = format!(
            "{} ({})",
            show_time(terms.expires_at, &TimeZone::system()),
            ui::until(terms.expires_at)
        );
        let uses = match terms.max_uses {
            None => format!("Any number of times; {} so far", lease.uses),
            Some(most) => format!("{} of {most} times so far", lease.uses),
        };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(ui::field_row("Why", terms.business_case.clone(), cx))
            .child(ui::field_row("For the ticket", opens, cx))
            .child(ui::field_row(
                "May be sent to",
                div().flex().flex_col().gap_1().children(to),
                cx,
            ))
            .child(ui::field_row("Until, or its ticket closes", until, cx))
            .child(ui::field_row("Used", uses, cx))
    }

    /// The buttons that settle one that waits, or end one that is live.
    fn settle(&self, lease: &Lease, now: u64, cx: &App) -> Option<Div> {
        let idle = !self.shell.vault.read(cx).busy;
        let button = |label, variant, doing, ask: own::Ask| {
            let vault = self.shell.vault.clone();
            ui::button(lease.id, label, variant, idle, move |_, window, cx| {
                act(&vault, doing, Ask::Own(ask.clone()), window, cx);
            })
        };
        if waits(lease, now) {
            let decide = |approve| own::Ask::Decide {
                lease: lease.id,
                approve,
            };
            return Some(
                actions()
                    .child(button(
                        "Allow",
                        ButtonVariant::Primary,
                        "Letting an agent lend a credential",
                        decide(true),
                    ))
                    .child(button(
                        "Deny",
                        ButtonVariant::Secondary,
                        "Refusing to lend a credential",
                        decide(false),
                    )),
            );
        }
        lease.is_live(now).then(|| {
            actions().child(button(
                "End now",
                ButtonVariant::Secondary,
                "Ending what an agent lent",
                own::Ask::Revoke(lease.id),
            ))
        })
    }

    /// One that waits for the user, to answer in place.
    fn asking(&self, lease: &Lease, now: u64, cx: &App) -> AnyElement {
        let label = self.shell.vault.read(cx).label_of(&lease.terms.credential);
        let title = format!(
            "Let {} lend {label} to {}?",
            self.agent(&lease.lender),
            self.agent(&lease.terms.recipient)
        );
        card(lease.id, IconName::Lock, Tone::Warning, title, cx)
            .child(self.facts(lease, cx))
            .children(self.settle(lease, now, cx))
            .finish()
    }

    fn row(&self, lease: &Lease, now: u64, cx: &mut Context<Self>) -> AnyElement {
        let (id, terms) = (lease.id, &lease.terms);
        let label = self.shell.vault.read(cx).label_of(&terms.credential);
        let (lender, recipient) = (self.agent(&lease.lender), self.agent(&terms.recipient));
        let open = lease.is_open(now);
        let words = match &self.of {
            Of::Credential(_) => format!("{lender} to {recipient}"),
            _ => format!("{label}: {lender} to {recipient}"),
        };
        let mut about = vec![];
        if !matches!(self.of, Of::Ticket(_)) {
            about.push(self.ticket(terms.ticket).to_string());
        }
        let standing = sentence_case(lease.standing(now));
        about.push(match open {
            true => format!("ends {}", ui::until(terms.expires_at)),
            false => standing.clone(),
        });
        if let Some(most) = terms.max_uses.filter(|_| open) {
            about.push(format!("used {} of {most} times", lease.uses));
        }
        let (pill, tone) = match open {
            true if waits(lease, now) => (standing, Tone::Warning),
            true => (standing, Tone::Success),
            false => ("Ended".to_owned(), Tone::Neutral),
        };
        let selector = format!("lease:{}", terms.credential);
        ui::row(format!("lease-{id}"), cx)
            .debug_selector(move || selector)
            .pressable(cx)
            .py_1()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(ui::clipped(words))
                    .child(ui::small(about.join(" · "), cx).truncate()),
            )
            .child(ui::status_pill(pill, tone, cx))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                open_one(&this.shell, id, window, cx);
            }))
            .into_any_element()
    }

    fn rows(&self, shown: &[Lease], now: u64, cx: &mut Context<Self>) -> Div {
        let (open, ended): (Vec<_>, Vec<_>) = shown.iter().partition(|lease| lease.is_open(now));
        let mut rows = div().flex().flex_col();
        for lease in open {
            rows = rows.child(self.row(lease, now, cx));
        }
        if ended.is_empty() {
            return rows;
        }
        let show = match self.ended {
            true => "Hide ended".to_owned(),
            false => format!("Show {} ended", ended.len()),
        };
        rows = rows.child(div().flex().child(ui::button(
            "leases",
            show,
            ButtonVariant::Ghost,
            true,
            cx.listener(|this, _, _, cx| {
                this.ended = !this.ended;
                cx.notify();
            }),
        )));
        if self.ended {
            for lease in ended {
                rows = rows.child(self.row(lease, now, cx));
            }
        }
        rows
    }

    /// One lease, whole.
    fn one(&self, lease: &Lease, now: u64, cx: &App) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(ui::field_row(
                        "Status",
                        sentence_case(lease.standing(now)),
                        cx,
                    ))
                    .child(ui::field_row("Lent by", self.agent(&lease.lender), cx))
                    .child(ui::field_row(
                        "Lent to",
                        self.agent(&lease.terms.recipient),
                        cx,
                    ))
                    .child(self.facts(lease, cx)),
            )
            .children(self.settle(lease, now, cx))
    }
}

/// `lent` where something else shows, while there is any.
pub fn any(lent: &Entity<Leases>, cx: &App) -> Option<Entity<Leases>> {
    let shown = lent.read(cx).shown(ui::now(), cx);
    (!shown.is_empty()).then(|| lent.clone())
}

/// Open the lease `id` in a dialog.
fn open_one(shell: &Shell, id: Id, window: &mut Window, cx: &mut App) {
    let label = {
        let vault = shell.vault.read(cx);
        let lease = vault.leases().iter().find(|lease| lease.id == id);
        lease.map(|lease| vault.label_of(&lease.terms.credential))
    };
    let title: SharedString = label.map_or_else(
        || "Lent credential".into(),
        |label| format!("{label}, lent").into(),
    );
    let view = cx.new(|cx| Leases::new(shell.clone(), Of::One(id), cx));
    ui::show(move |_| title.clone(), 560., view, window, cx);
}

/// All that agents lent, on Vault & security.
pub fn page_card(vault: &Vault, leases: &Entity<Leases>, cx: &App) -> Div {
    let body = match &vault.lent {
        Some(Ok(lent)) if lent.is_empty() => ui::muted("Nothing is lent.", cx).into_any_element(),
        Some(Ok(_)) => leases.clone().into_any_element(),
        Some(Err(report)) => ui::problem("Not read", report, cx).into_any_element(),
        None => ui::muted("Reading…", cx).into_any_element(),
    };
    ui::card("Lent between agents", body, cx)
}

impl Render for Leases {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = ui::now();
        let shown = self.shown(now, cx);
        self.name(&shown, cx);
        let Some(first) = shown.first() else {
            return match self.of {
                Of::One(_) => ui::muted("The vault no longer lists it.", cx),
                _ => div(),
            };
        };
        match self.of {
            Of::One(_) => self.one(first, now, cx),
            Of::Waiting => div()
                .flex()
                .flex_col()
                .gap_2()
                .children(shown.iter().map(|lease| self.asking(lease, now, cx))),
            Of::All => self.rows(&shown, now, cx),
            Of::Agent(_) => ui::card("Lent credentials", self.rows(&shown, now, cx), cx),
            Of::Credential(_) | Of::Ticket(_) => {
                ui::fact("Lent credentials", self.rows(&shown, now, cx), cx)
            }
        }
    }
}
