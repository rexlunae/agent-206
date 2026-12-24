//! The form that opens a ticket, and the same one to edit it.
use super::{UNNAMED, called, holders, named};
use crate::forms::{self, Form, Saving};
use crate::gateway::{self, Fresh, Gateway};
use crate::ui;
use a206_core::tickets::{
    Link, Party, Ticket, TicketChange, TicketDraft, TicketEdit, TicketKind, TicketPriority,
    TicketSummary,
};
use a206_core::words::link_kind;
use a206_core::{Agents, Command, Id};
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::input::{Input, InputState, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, SharedString, Window, div};
use std::collections::BTreeSet;

type MakeLink = fn(String) -> Link;

/// The kinds of link a ticket carries.
const LINKS: [MakeLink; 4] = [Link::PullRequest, Link::WorkItem, Link::Commit, Link::Url];

struct LinkField {
    kind: usize,
    target: Entity<InputState>,
}

/// What a new ticket has and an edit leaves alone.
struct Opening {
    acceptance: Entity<TextareaState>,
    owner: Party,
    kind: TicketKind,
    backlog: bool,
}

/// What the form is for.
enum Purpose {
    Open(Opening),
    /// Editing a ticket, read at this revision.
    Edit {
        id: Id,
        revision: u64,
    },
}

pub struct TicketForm {
    gateway: Entity<Gateway>,
    project: Id,
    /// The agents' names, which the journal does not tell of: the form reads
    /// them as it opens.
    agents: Fresh<Agents>,
    /// The project's other tickets, to be its parent or to wait for.
    others: Vec<(Id, SharedString)>,
    purpose: Purpose,
    title: Entity<InputState>,
    brief: Entity<TextareaState>,
    priority: TicketPriority,
    parent: Option<Id>,
    depends_on: BTreeSet<Id>,
    links: Vec<LinkField>,
    saving: Saving,
}

/// Open the form for a new ticket in `project`.
pub fn new_ticket(
    gateway: &Entity<Gateway>,
    project: Id,
    agents: Option<Agents>,
    others: &[TicketSummary],
    window: &mut Window,
    cx: &mut App,
) {
    let owner = holders(&gateway.read(cx).snapshot, project, agents.as_ref())
        .into_iter()
        .find(|party| *party != Party::User)
        .unwrap_or(Party::User);
    let gateway = gateway.clone();
    let others = others
        .iter()
        .map(|ticket| (ticket.id, called(&ticket.key, &ticket.title)))
        .collect();
    let form = cx.new(|cx| {
        // The names known so far, until the form has read them itself.
        let mut known = Fresh::default();
        known.value = agents;
        let opening = Opening {
            acceptance: forms::text("", 3, window, cx),
            owner,
            kind: TicketKind::Task,
            backlog: false,
        };
        TicketForm {
            gateway,
            project,
            agents: known,
            others,
            purpose: Purpose::Open(opening),
            title: forms::line("", "What is to be done", window, cx),
            brief: forms::text("", 4, window, cx),
            priority: TicketPriority::Normal,
            parent: None,
            depends_on: BTreeSet::new(),
            links: vec![],
            saving: Saving::default(),
        }
    });
    show(form, "New ticket".into(), window, cx);
}

/// Open the form on `ticket` as it is now.
pub fn edit_ticket(
    gateway: &Entity<Gateway>,
    ticket: &Ticket,
    mut others: Vec<(Id, SharedString)>,
    window: &mut Window,
    cx: &mut App,
) {
    let gateway = gateway.clone();
    others.retain(|(id, _)| *id != ticket.id);
    // What it is tied to stays there to be taken off, named or not.
    for tied in ticket.parent.iter().chain(&ticket.depends_on) {
        if !others.iter().any(|(id, _)| id == tied) {
            others.push((*tied, UNNAMED.into()));
        }
    }
    let form = cx.new(|cx| {
        let links = ticket
            .links
            .iter()
            .map(|link| LinkField {
                kind: LINKS
                    .iter()
                    .position(|make| make(link.target().to_owned()) == *link)
                    .unwrap_or(0),
                target: forms::line(link.target().to_owned(), "", window, cx),
            })
            .collect();
        TicketForm {
            gateway,
            project: ticket.project,
            agents: Fresh::default(),
            others,
            purpose: Purpose::Edit {
                id: ticket.id,
                revision: ticket.revision,
            },
            title: forms::line(ticket.title.clone(), "", window, cx),
            brief: forms::text(ticket.brief.clone(), 6, window, cx),
            priority: ticket.priority,
            parent: ticket.parent,
            depends_on: ticket.depends_on.clone(),
            links,
            saving: Saving::default(),
        }
    });
    show(form, format!("Edit {}", ticket.key).into(), window, cx);
}

fn show(form: Entity<TicketForm>, title: SharedString, window: &mut Window, cx: &mut App) {
    let field = form.read(cx).title.clone();
    forms::open(title, 640., form, window, cx);
    field.update(cx, |field, cx| field.focus(window, cx));
}

/// Acceptance criteria, one a line; blank lines say nothing.
fn criteria(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

impl TicketForm {
    fn command(&self, cx: &App) -> Command {
        let title = forms::written(&self.title, cx);
        let brief = forms::whole_text(&self.brief, cx);
        let links: Vec<Link> = self
            .links
            .iter()
            .map(|field| (field.kind, forms::written(&field.target, cx)))
            .filter(|(_, target)| !target.is_empty())
            .filter_map(|(kind, target)| LINKS.get(kind).map(|make| make(target)))
            .collect();
        let (priority, parent) = (self.priority, self.parent);
        let depends_on = self.depends_on.clone();
        match &self.purpose {
            Purpose::Open(opening) => Command::OpenTicket {
                draft: TicketDraft {
                    project: self.project,
                    kind: opening.kind,
                    title,
                    brief,
                    acceptance: criteria(&forms::written_text(&opening.acceptance, cx)),
                    priority,
                    owner: opening.owner.clone(),
                    parent,
                    depends_on,
                    links,
                    backlog: opening.backlog,
                },
            },
            Purpose::Edit { id, revision } => Command::ChangeTicket {
                id: *id,
                expected_revision: Some(*revision),
                change: TicketChange::Edit(TicketEdit {
                    title,
                    brief,
                    priority,
                    parent,
                    depends_on,
                    links,
                }),
            },
        }
    }

    fn opening(&self) -> Option<&Opening> {
        match &self.purpose {
            Purpose::Open(opening) => Some(opening),
            Purpose::Edit { .. } => None,
        }
    }

    fn set(&mut self, change: impl FnOnce(&mut Opening), cx: &mut Context<Self>) {
        if let Purpose::Open(opening) = &mut self.purpose {
            change(opening);
        }
        cx.notify();
    }
}

impl Form for TicketForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if forms::written(&self.title, cx).is_empty() {
            return;
        }
        let command = self.command(cx);
        let gateway = self.gateway.clone();
        let doing = match self.purpose {
            Purpose::Open(_) => "Opening the ticket",
            Purpose::Edit { .. } => "Editing the ticket",
        };
        forms::save(self, &gateway, doing, command, window, cx, |_, _, _| {});
    }
}

impl Render for TicketForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.opening().is_some() {
            let gateway = self.gateway.clone();
            gateway::keep_fresh(
                self,
                &gateway,
                |form| &mut form.agents,
                |_| Command::Agents,
                gateway::agents,
                cx,
            );
        }
        let ready = !forms::written(&self.title, cx).is_empty();
        let agents = self.agents.value.as_ref();
        let mut parents = vec![(None, SharedString::from("None"))];
        parents.extend(
            self.others
                .iter()
                .map(|(id, name)| (Some(*id), name.clone())),
        );
        let mut choices = vec![];
        if let Some(opening) = self.opening() {
            let parties = holders(
                &self.gateway.read(cx).snapshot.clone(),
                self.project,
                agents,
            );
            let this = cx.entity().downgrade();
            choices.push((
                "Owner",
                ui::choice(
                    "Owner",
                    &opening.owner,
                    named(&parties, agents),
                    move |owner, _, cx| {
                        this.update(cx, |form, cx| form.set(|o| o.owner = owner, cx))
                            .ok();
                    },
                ),
            ));
        }
        let this = cx.entity().downgrade();
        choices.push((
            "Priority",
            ui::choice(
                "Priority",
                &self.priority,
                TicketPriority::ALL.map(|p| (p, p.label().into())).to_vec(),
                move |priority, _, cx| {
                    this.update(cx, |form, cx| {
                        form.priority = priority;
                        cx.notify();
                    })
                    .ok();
                },
            ),
        ));
        if let Some(opening) = self.opening() {
            let this = cx.entity().downgrade();
            choices.push((
                "Kind",
                ui::choice(
                    "Kind",
                    &opening.kind,
                    vec![
                        (TicketKind::Task, "Task".into()),
                        (TicketKind::Goal, "Goal".into()),
                    ],
                    move |kind, _, cx| {
                        this.update(cx, |form, cx| form.set(|o| o.kind = kind, cx))
                            .ok();
                    },
                ),
            ));
        }
        if !self.others.is_empty() {
            let this = cx.entity().downgrade();
            choices.push((
                "Part of",
                ui::choice("Part of", &self.parent, parents, move |parent, _, cx| {
                    this.update(cx, |form, cx| {
                        form.parent = parent;
                        cx.notify();
                    })
                    .ok();
                }),
            ));
            let this = cx.entity().downgrade();
            choices.push((
                "Waits for",
                ui::several(
                    "Waits for",
                    "None",
                    &self.depends_on,
                    self.others.clone(),
                    move |tickets, _, cx| {
                        this.update(cx, |form, cx| {
                            form.depends_on = tickets;
                            cx.notify();
                        })
                        .ok();
                    },
                ),
            ));
        }
        let choices = forms::beside(choices, cx);
        let mut links = div().flex().flex_col().gap_2();
        for (at, link) in self.links.iter().enumerate() {
            let this = cx.entity().downgrade();
            links = links.child(
                div()
                    .id(at)
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(ui::choice(
                        "Link kind",
                        &link.kind,
                        LINKS
                            .iter()
                            .enumerate()
                            .map(|(kind, make)| (kind, link_kind(&make(String::new())).into()))
                            .collect(),
                        move |kind, _, cx| {
                            this.update(cx, |form, cx| {
                                if let Some(link) = form.links.get_mut(at) {
                                    link.kind = kind;
                                }
                                cx.notify();
                            })
                            .ok();
                        },
                    ))
                    .child(ui::filled(
                        "Link target",
                        Input::new(&link.target).aria_label("Link target"),
                    ))
                    .child(ui::button(
                        format!("link-{at}"),
                        "Remove",
                        ButtonVariant::Ghost,
                        true,
                        cx.listener(move |form, _, _, cx| {
                            if at < form.links.len() {
                                form.links.remove(at);
                            }
                            cx.notify();
                        }),
                    )),
            );
        }
        let links = links.child(div().flex().child(ui::button(
            "ticket",
            "Add link",
            ButtonVariant::Secondary,
            true,
            cx.listener(|form, _, window, cx| {
                let target = forms::line("", "Address or ID", window, cx);
                target.update(cx, |field, cx| field.focus(window, cx));
                form.links.push(LinkField { kind: 0, target });
                cx.notify();
            }),
        )));
        let opening = self.opening();
        let acceptance = opening.map(|opening| {
            forms::text_field(
                "Acceptance criteria",
                Some("One a line. Each is checked, with evidence, before the ticket is done."),
                &opening.acceptance,
                cx,
            )
        });
        let backlog = opening.map(|opening| {
            ui::check(
                "Keep in the backlog",
                opening.backlog,
                cx.listener(|form, keep: &bool, _, cx| {
                    let keep = *keep;
                    form.set(|opening| opening.backlog = keep, cx);
                }),
            )
        });
        let verb = match self.purpose {
            Purpose::Open(_) => "Open ticket",
            Purpose::Edit { .. } => "Save",
        };
        forms::fields()
            .child(forms::line_field("Title", None, &self.title, cx))
            .child(forms::text_field(
                "Brief",
                Some("What is wanted and why, in Markdown"),
                &self.brief,
                cx,
            ))
            .children(acceptance)
            .child(choices)
            .child(forms::field("Links", None, links, cx))
            .children(backlog)
            .child(forms::footer(self, verb, ready, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn criteria_are_the_lines_that_say_something() {
        assert_eq!(
            criteria("  Tests pass \n\n Docs updated\n"),
            ["Tests pass", "Docs updated"]
        );
    }
}
