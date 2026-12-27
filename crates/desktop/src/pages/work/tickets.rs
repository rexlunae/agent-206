//! The ticket board: a column for each status, or for each holder.
use super::lanes::{self, Dragged, Lane};
use super::{Group, Whose, Work};
use crate::forms::{self, Question};
use crate::gateway::Line;
use crate::tickets::{self, Beside, Move, dialog, holders, moving, status_tone};
use crate::ui::{self, Tone};
use a206_core::tickets::{
    MAX_PAGE, Party, TicketChange, TicketPage, TicketQuery, TicketStatus, TicketSummary,
};
use a206_core::words::{party_name, team_name};
use a206_core::{Command, ErrorReport, Id, Project, Snapshot};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, EmptyState};
use gpui_kit::component::Sizable;
use gpui_kit::component::input::Input;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, Div, SharedString, Window, div, px};
use std::rc::Rc;

/// The first `pages` pages of what `query` finds, as one.
pub async fn read_pages(
    line: Line,
    mut query: TicketQuery,
    pages: u32,
) -> Result<TicketPage, ErrorReport> {
    let mut all = TicketPage {
        tickets: vec![],
        next: None,
    };
    for _ in 0..pages.max(1) {
        let command = Command::Tickets {
            query: query.clone(),
        };
        let page = line.ask(command).await.and_then(tickets::page)?;
        all.tickets.extend(page.tickets);
        all.next = page.next;
        query.before = page.next;
        if page.next.is_none() {
            break;
        }
    }
    Ok(all)
}

impl Work {
    pub(super) fn query(&self, project: Id, cx: &Context<Self>) -> TicketQuery {
        let words = forms::written(&self.find, cx);
        TicketQuery {
            project,
            // None named means the open ones.
            statuses: if self.closed {
                TicketStatus::ALL.into()
            } else {
                Default::default()
            },
            text: (!words.is_empty()).then_some(words),
            limit: MAX_PAGE,
            ..TicketQuery::default()
        }
    }

    /// Everyone who can hold a ticket, then anyone else who still does.
    fn parties(&self, snapshot: &Snapshot, project: Id) -> Vec<Party> {
        let mut parties = holders(snapshot, project, self.agents.value.as_ref());
        for ticket in self.tickets.value.iter().flat_map(|page| &page.tickets) {
            if !parties.contains(&ticket.assignee) {
                parties.push(ticket.assignee.clone());
            }
        }
        parties
    }

    /// The choice of whose tickets show: one holder's, or a manager's
    /// team's.
    fn whose(&self, parties: Vec<Party>, cx: &mut Context<Self>) -> AnyElement {
        let agents = self.agents.value.as_ref();
        let mut options = vec![(Whose::Anyone, "Held by anyone".into())];
        options.extend(
            tickets::named(&parties, agents)
                .into_iter()
                .map(|(party, name)| (Whose::Holder(party), name)),
        );
        let managers = agents.into_iter().flat_map(|agents| &agents.agents);
        options.extend(
            managers
                .filter(|agent| !agent.team().is_empty())
                .map(|agent| {
                    let whose = Whose::Team(agent.id.clone());
                    (whose, team_name(&agent.name).into())
                }),
        );
        let this = cx.entity().downgrade();
        ui::choice("Held by", &self.whose, options, move |whose, _, cx| {
            this.update(cx, |this, cx| {
                this.whose = whose;
                cx.notify();
            })
            .ok();
        })
    }

    pub(super) fn ticket_tools(
        &self,
        snapshot: &Snapshot,
        project: &Project,
        cx: &mut Context<Self>,
    ) -> Div {
        let whose = self.whose(self.parties(snapshot, project.id), cx);
        let this = cx.entity().downgrade();
        div()
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .w(px(200.))
                    .child(Input::new(&self.find).small().aria_label("Find tickets")),
            )
            .child(whose)
            .child(ui::check(
                "Show closed",
                self.closed,
                cx.listener(|this, closed: &bool, _, cx| {
                    this.closed = *closed;
                    this.ask_anew();
                    cx.notify();
                }),
            ))
            .child(ui::segmented(
                "ticket-group",
                self.group,
                &[(Group::Status, "By status"), (Group::Holder, "By holder")],
                move |group, _, cx| {
                    this.update(cx, |this, cx| {
                        this.group = group;
                        cx.notify();
                    })
                    .ok();
                },
                cx,
            ))
    }

    pub(super) fn ticket_board(
        &self,
        snapshot: &Snapshot,
        project: &Project,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(page) = &self.tickets.value else {
            return div()
                .px_5()
                .when(self.tickets.failure.is_none(), |body| {
                    body.child(ui::muted("Reading the tickets…", cx))
                })
                .into_any_element();
        };
        let finding = !forms::written(&self.find, cx).is_empty();
        if page.tickets.is_empty() {
            let title = if finding {
                "No ticket matches"
            } else {
                "No open tickets"
            };
            return div()
                .p_5()
                .child(EmptyState::new("tickets-empty", title).icon(IconName::Check))
                .into_any_element();
        }
        let board = match self.group {
            Group::Status => self.by_status(page, cx),
            Group::Holder => self.by_holder(page, snapshot, project, cx),
        };
        let shown = page.tickets.len();
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(board)
            .when(page.next.is_some(), |body| {
                body.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .px_5()
                        .pb_3()
                        .child(ui::small(format!("The newest {shown} tickets"), cx))
                        .child(ui::button(
                            project.id,
                            "Show older",
                            ButtonVariant::Secondary,
                            true,
                            cx.listener(|this, _, _, cx| {
                                this.pages += 1;
                                this.tickets.again();
                                cx.notify();
                            }),
                        )),
                )
            })
            .into_any_element()
    }

    fn by_status(&self, page: &TicketPage, cx: &mut Context<Self>) -> AnyElement {
        let agents = self.agents.value.as_ref();
        let lanes = TicketStatus::ALL
            .into_iter()
            .filter(|status| self.closed || status.is_open())
            .map(|status| {
                let tickets = page
                    .tickets
                    .iter()
                    .filter(|t| t.status == status && self.whose.has(&t.assignee, agents));
                let this = cx.entity().downgrade();
                Lane {
                    title: status.label().into(),
                    tone: status_tone(status),
                    cards: self.cards(tickets, Beside::Holder, cx),
                    takes: Rc::new(move |ticket: &TicketSummary| {
                        moving(ticket.status, status).is_some()
                    }),
                    drop: Rc::new(move |ticket, window, cx| {
                        this.update(cx, |this, cx| this.move_to(ticket, status, window, cx))
                            .ok();
                    }),
                }
            })
            .collect();
        lanes::board("tickets-by-status", lanes, cx)
    }

    fn by_holder(
        &self,
        page: &TicketPage,
        snapshot: &Snapshot,
        project: &Project,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let agents = self.agents.value.as_ref();
        let able = holders(snapshot, project.id, agents);
        let lanes = self
            .parties(snapshot, project.id)
            .into_iter()
            .filter(|party| self.whose.has(party, agents))
            .map(|party| {
                let tickets = page.tickets.iter().filter(|t| t.assignee == party);
                let this = cx.entity().downgrade();
                let can = able.contains(&party);
                let to = party.clone();
                Lane {
                    title: party_name(&party, agents).into(),
                    tone: match party {
                        Party::User => Tone::Warning,
                        Party::Agent(_) => Tone::Accent,
                    },
                    cards: self.cards(tickets, Beside::Status, cx),
                    takes: Rc::new(move |ticket: &TicketSummary| can && gives(ticket, &to)),
                    drop: Rc::new(move |ticket, window, cx| {
                        this.update(cx, |this, cx| this.give(ticket, &party, window, cx))
                            .ok();
                    }),
                }
            })
            .collect();
        lanes::board("tickets-by-holder", lanes, cx)
    }

    fn cards<'a>(
        &self,
        tickets: impl Iterator<Item = &'a TicketSummary>,
        beside: Beside,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let agents = self.agents.value.as_ref();
        tickets
            .map(|ticket| {
                let (shell, id) = (self.shell.clone(), ticket.id);
                lanes::draggable(
                    SharedString::from(format!("ticket-{id}")),
                    format!("ticket:{}", ticket.key),
                    tickets::card(ticket, beside, agents, cx),
                    Dragged {
                        value: ticket.clone(),
                        title: format!("{} · {}", ticket.key, ticket.title).into(),
                    },
                    move |window, cx| dialog::open(&shell, id, window, cx),
                    cx,
                )
            })
            .collect()
    }

    fn move_to(
        &mut self,
        ticket: &TicketSummary,
        to: TicketStatus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match moving(ticket.status, to) {
            None => {}
            Some(Move::Cancel) => {
                dialog::cancel(
                    &self.shell,
                    &ticket.key,
                    ticket.id,
                    ticket.revision,
                    window,
                    cx,
                );
            }
            Some(Move::Change(change)) => {
                let what = format!("{} did not move to {}", ticket.key, to.label());
                self.change(what, changing(ticket, change), window, cx);
            }
        }
    }

    /// Give `ticket` to `to`. A run holds an active one, so it is handed off
    /// with a note instead.
    fn give(
        &mut self,
        ticket: &TicketSummary,
        to: &Party,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = party_name(to, self.agents.value.as_ref());
        if ticket.status != TicketStatus::Active {
            let what = format!("{} did not go to {name}", ticket.key);
            let change = TicketChange::Assign { to: to.clone() };
            self.change(what, changing(ticket, change), window, cx);
            return;
        }
        let question = Question {
            title: format!("Hand {} to {name}", ticket.key).into(),
            label: "Note",
            hint: Some("What the next agent needs to know"),
            verb: "Hand off",
            doing: "Handing off the ticket",
            written: String::new(),
        };
        let (ticket, to) = (ticket.clone(), to.clone());
        forms::ask(question, &self.shell.gateway, window, cx, move |note| {
            let to = to.clone();
            changing(&ticket, TicketChange::HandOff { to, note })
        });
    }
}

/// Whether the user can give `ticket` to `to`.
fn gives(ticket: &TicketSummary, to: &Party) -> bool {
    match ticket.status {
        TicketStatus::Active => ticket.owner != *to && to.agent().is_some(),
        status => status.is_open() && ticket.assignee != *to,
    }
}

fn changing(ticket: &TicketSummary, change: TicketChange) -> Command {
    Command::ChangeTicket {
        id: ticket.id,
        expected_revision: Some(ticket.revision),
        change,
    }
}
