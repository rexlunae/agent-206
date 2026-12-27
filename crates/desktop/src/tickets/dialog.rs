//! One ticket in a dialog: what is wanted and how to tell it is done, who
//! holds it and who held it before, its history, and the changes the user
//! makes to it. It follows the ticket while it is open.
use super::{
    Move, UNNAMED, called, form, holder, holders, moving, named, priority_tone, status_tone,
};
use crate::dialogs;
use crate::forms::{self, Question};
use crate::gateway::{self, Fresh};
use crate::pages::Shell;
use crate::places::Place;
use crate::ui::{self, Colors, Pressable as _, Shades as _, Tone};
use crate::vault::leases::{self, Leases, Of};
use crate::watchers::{self, About};
use a206_core::tickets::{
    Criterion, MAX_PAGE, Party, StatusChange, Ticket, TicketChange, TicketEdit, TicketEntry,
    TicketHistory, TicketKind, TicketPage, TicketPriority, TicketQuery, TicketStatus, TicketTrail,
    TicketView, Verdict, WaitingOn,
};
use a206_core::watchers::WatcherPost;
use a206_core::words::{
    actor_name, ago, blocks_done, duration, link_kind, post_outcome, requester_name, sentence_case,
    ticket_entry, waiting_text,
};
use a206_core::{Agents, Command, ErrorReport, Id, Reply};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, Icon, IconSize};
use gpui_kit::component::WindowExt;
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::text::TextView;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ClickEvent, Context, Div, Entity, FontWeight, SharedString, Window, div, px,
};
use std::collections::BTreeMap;

#[cfg(test)]
mod tests;

/// How many older history entries are read at a time.
const HISTORY_PAGE: u32 = 50;

pub struct TicketDialog {
    shell: Shell,
    id: Id,
    ticket: Fresh<TicketView>,
    trail: Fresh<TicketTrail>,
    agents: Fresh<Agents>,
    /// The project's open tickets, which name the ones this waits for.
    others: Fresh<TicketPage>,
    /// What the tickets it names that are not among those are called, once
    /// read: closed ones, or open ones past the first page.
    named: BTreeMap<Id, Option<SharedString>>,
    /// Its history as far as it is read, newest first and without a gap.
    history: Vec<TicketEntry>,
    /// What was posted to messengers about the latest entries.
    posts: Fresh<Vec<WatcherPost>>,
    /// The same for the older ones, as they are read.
    older_posts: Vec<WatcherPost>,
    reading_older: bool,
    comment: Entity<TextareaState>,
    /// The credentials lent for it.
    lent: Entity<Leases>,
    busy: bool,
    failure: Option<ErrorReport>,
    /// The ticket was read and drawn.
    drawn: bool,
}

/// Open the ticket `id` in a dialog, over whatever shows it.
pub fn open(shell: &Shell, id: Id, window: &mut Window, cx: &mut App) {
    let shell = shell.clone();
    let view = cx.new(|cx| TicketDialog::new(shell, id, window, cx));
    let shown = view.clone();
    let title = move |cx: &App| {
        view.read(cx).ticket.value.as_ref().map_or_else(
            || SharedString::from("Ticket"),
            |shown| format!("{} · {}", shown.ticket.key, shown.ticket.title).into(),
        )
    };
    ui::show(title, 940., shown, window, cx);
}

fn view(reply: Reply) -> Result<TicketView, ErrorReport> {
    match reply {
        Reply::Ticket(view) => Ok(*view),
        _ => Err(gateway::unexpected("a ticket")),
    }
}

fn trail(reply: Reply) -> Result<TicketTrail, ErrorReport> {
    match reply {
        Reply::TicketTrail(trail) => Ok(trail),
        _ => Err(gateway::unexpected("a ticket’s trail")),
    }
}

fn history(reply: Reply) -> Result<TicketHistory, ErrorReport> {
    match reply {
        Reply::TicketHistory(history) => Ok(history),
        _ => Err(gateway::unexpected("a ticket’s history")),
    }
}

fn posts(reply: Reply) -> Result<Vec<WatcherPost>, ErrorReport> {
    history(reply).map(|history| history.posts)
}

/// Put the latest entries, `recent`, on top of the `known` ones. When so much
/// happened that entries between them are missing, only `recent` stays, and
/// the older ones are read again when asked for.
fn gather(known: &mut Vec<TicketEntry>, recent: &[TicketEntry]) {
    let newest = |entries: &[TicketEntry]| entries.first().map(|entry| entry.seq);
    let (Some(oldest), before) = (recent.last(), newest(known)) else {
        return;
    };
    if before == newest(recent) {
        return;
    }
    if before.is_some_and(|before| before + 1 >= oldest.seq) {
        known.retain(|entry| entry.seq < oldest.seq);
    } else {
        known.clear();
    }
    known.splice(0..0, recent.iter().cloned());
}

impl TicketDialog {
    fn new(shell: Shell, id: Id, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        let lent = cx.new(|cx| Leases::new(shell.clone(), Of::Ticket(id), cx));
        cx.observe(&lent, |_, _, cx| cx.notify()).detach();
        Self {
            shell,
            id,
            ticket: Fresh::default(),
            trail: Fresh::default(),
            agents: Fresh::default(),
            others: Fresh::default(),
            named: BTreeMap::new(),
            history: vec![],
            posts: Fresh::default(),
            older_posts: vec![],
            reading_older: false,
            comment: forms::text("", 2, window, cx),
            lent,
            busy: false,
            failure: None,
            drawn: false,
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let gateway = self.shell.gateway.clone();
        gateway::keep_fresh(
            self,
            &gateway,
            |this| &mut this.ticket,
            |this| Command::Ticket { id: this.id },
            view,
            cx,
        );
        gateway::keep_fresh(
            self,
            &gateway,
            |this| &mut this.trail,
            |this| Command::TicketTrail { id: this.id },
            trail,
            cx,
        );
        gateway::keep_fresh(
            self,
            &gateway,
            |this| &mut this.posts,
            |this| Command::TicketHistory {
                id: this.id,
                before: None,
                limit: HISTORY_PAGE,
            },
            posts,
            cx,
        );
        gateway::keep_fresh(
            self,
            &gateway,
            |this| &mut this.agents,
            |_| Command::Agents,
            gateway::agents,
            cx,
        );
        if let Some(project) = self.ticket.value.as_ref().map(|view| view.ticket.project) {
            gateway::keep_fresh(
                self,
                &gateway,
                |this| &mut this.others,
                |_| Command::Tickets {
                    query: TicketQuery {
                        project,
                        limit: MAX_PAGE,
                        ..TicketQuery::default()
                    },
                },
                super::page,
                cx,
            );
        }
        if let Some(view) = &self.ticket.value {
            gather(&mut self.history, &view.recent);
        }
        self.name_the_rest(cx);
    }

    /// Read the tickets this one names that are not among the open ones.
    fn name_the_rest(&mut self, cx: &mut Context<Self>) {
        let (Some(shown), Some(page)) = (&self.ticket.value, &self.others.value) else {
            return;
        };
        let ticket = &shown.ticket;
        let unnamed: Vec<Id> = (ticket.parent.iter().chain(&ticket.depends_on))
            .filter(|id| !page.tickets.iter().any(|open| open.id == **id))
            .filter(|id| !self.named.contains_key(id))
            .copied()
            .collect();
        let gateway = self.shell.gateway.clone();
        for id in unnamed {
            self.named.insert(id, None);
            let command = Command::Ticket { id };
            gateway::read(&gateway, command, cx, move |this, result, _| {
                match result.and_then(view) {
                    Ok(view) => {
                        let ticket = &view.ticket;
                        let mut words = called(&ticket.key, &ticket.title).to_string();
                        if !ticket.status.is_open() {
                            words.push_str(&format!(" ({})", ticket.status.label().to_lowercase()));
                        }
                        this.named.insert(id, Some(words.into()));
                    }
                    Err(report) => this.failure = Some(report),
                }
            });
        }
    }

    /// The tickets of the project this one can be tied to, and those it is
    /// tied to already.
    fn ties(&self) -> Vec<(Id, SharedString)> {
        let open = self.others.value.iter().flat_map(|page| &page.tickets);
        let named = self.named.iter();
        open.map(|ticket| (ticket.id, called(&ticket.key, &ticket.title)))
            .chain(named.filter_map(|(id, words)| Some((*id, words.clone()?))))
            .collect()
    }

    fn change(&mut self, change: TicketChange, window: &Window, cx: &mut Context<Self>) {
        self.make(vec![change], window, cx);
    }

    /// Make `changes` one after another, each naming the revision the one
    /// before left; a comment needs none. The rest wait on each success.
    fn make(&mut self, mut changes: Vec<TicketChange>, window: &Window, cx: &mut Context<Self>) {
        if self.busy || changes.is_empty() {
            return;
        }
        let change = changes.remove(0);
        self.busy = true;
        self.failure = None;
        let comment = matches!(change, TicketChange::Comment(_));
        let revision = self.ticket.value.as_ref().map(|view| view.ticket.revision);
        let command = Command::ChangeTicket {
            id: self.id,
            expected_revision: revision.filter(|_| !comment),
            change,
        };
        let gateway = self.shell.gateway.clone();
        gateway::change(
            &gateway,
            "Changing the ticket",
            command,
            window,
            cx,
            move |this, result, window, cx| {
                this.busy = false;
                // Whatever came of it, the ticket may have changed.
                this.ticket.again();
                this.trail.again();
                match result.and_then(view) {
                    Ok(view) => {
                        this.ticket.value = Some(view);
                        if comment {
                            this.comment
                                .update(cx, |field, cx| field.set_value("", window, cx));
                        }
                        this.make(changes, window, cx);
                    }
                    Err(report) => this.failure = Some(report),
                }
            },
        );
        cx.notify();
    }

    /// Ask for the words `make` turns into a change of the ticket.
    fn ask(
        &self,
        question: Question,
        ticket: &Ticket,
        window: &mut Window,
        cx: &mut App,
        make: impl Fn(String) -> TicketChange + 'static,
    ) {
        let (id, revision) = (ticket.id, ticket.revision);
        forms::ask(question, &self.shell.gateway, window, cx, move |words| {
            Command::ChangeTicket {
                id,
                expected_revision: Some(revision),
                change: make(words),
            }
        });
    }

    fn read_older(&mut self, cx: &mut Context<Self>) {
        let Some(before) = self.history.last().map(|entry| entry.seq) else {
            return;
        };
        if std::mem::replace(&mut self.reading_older, true) {
            return;
        }
        let command = Command::TicketHistory {
            id: self.id,
            before: Some(before),
            limit: HISTORY_PAGE,
        };
        let gateway = self.shell.gateway.clone();
        gateway::read(&gateway, command, cx, move |this, result, _| {
            this.reading_older = false;
            match result.and_then(history) {
                // Dropped when it no longer goes on from what is shown.
                Ok(page) => {
                    if this.history.last().is_some_and(|last| last.seq == before) {
                        this.history.extend(page.entries);
                        this.older_posts.extend(page.posts);
                    }
                }
                Err(report) => this.failure = Some(report),
            }
        });
        cx.notify();
    }

    /// The row of what the user can do with the ticket now.
    fn actions(&self, ticket: &Ticket, cx: &mut Context<Self>) -> Div {
        let ready = !self.busy && self.shell.gateway.read(cx).ready();
        let agents = self.agents.value.as_ref();
        let open = ticket.status.is_open();
        let unchecked = ticket.acceptance.iter().filter(|c| c.check.is_none());
        let blocked = blocks_done(ticket.kind, unchecked.count());
        let snapshot = self.shell.gateway.read(cx).snapshot.clone();
        let mut row = div().flex().flex_wrap().items_center().gap_2();
        let verdict = ticket.status == TicketStatus::Review;
        if verdict {
            row = row
                .child(ui::button(
                    ticket.id,
                    "Approve",
                    ButtonVariant::Primary,
                    ready && !blocked,
                    cx.listener(|this, _, window, cx| {
                        this.change(TicketChange::Review(Verdict::Approve), window, cx);
                    }),
                ))
                .child(ui::button(
                    ticket.id,
                    "Request changes",
                    ButtonVariant::Secondary,
                    ready,
                    cx.listener({
                        let ticket = ticket.clone();
                        move |this, _, window, cx| {
                            let question = Question {
                                title: format!("Request changes to {}", ticket.key).into(),
                                label: "What to change",
                                hint: None,
                                verb: "Request changes",
                                doing: "Requesting changes",
                                written: String::new(),
                            };
                            this.ask(question, &ticket, window, cx, |words| {
                                TicketChange::Review(Verdict::RequestChanges(words))
                            });
                        }
                    }),
                ));
        }
        row = row.child(self.move_menu(ticket, ready, blocked, cx));
        // A run holds an active ticket; it is handed on, not reassigned.
        let hands_off =
            matches!(ticket.status, TicketStatus::Ready | TicketStatus::Active) && ready;
        let to: Vec<Party> = holders(&snapshot, ticket.project, agents)
            .into_iter()
            .filter(|party| party.agent().is_some() && *party != ticket.owner)
            .collect();
        if hands_off && !to.is_empty() {
            row = row.child(self.hand_off_menu(ticket, named(&to, agents), cx));
        }
        let (shell, about) = (self.shell.clone(), About::Ticket(Box::new(ticket.clone())));
        let more = ui::more("More", ready, move |menu, _, _| {
            menu.item(watchers::entry(&shell, about.clone()))
        });
        row.when(open, |row| {
            row.child(ui::button(
                ticket.id,
                "Edit",
                ButtonVariant::Secondary,
                ready,
                cx.listener({
                    let ticket = ticket.clone();
                    move |this, _, window, cx| {
                        form::edit_ticket(&this.shell.gateway, &ticket, this.ties(), window, cx);
                    }
                }),
            ))
        })
        .child(more)
    }

    fn move_menu(
        &self,
        ticket: &Ticket,
        ready: bool,
        blocked: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let this = cx.entity().downgrade();
        let ticket = ticket.clone();
        ui::act_menu("Move to", false, ready, cx, move |mut menu, _, _| {
            for to in TicketStatus::ALL {
                let Some(way) = moving(ticket.status, to) else {
                    continue;
                };
                let waits = blocked && to == TicketStatus::Done;
                let label = if waits {
                    "Done, once every criterion is checked"
                } else {
                    to.label()
                };
                let (this, ticket) = (this.clone(), ticket.clone());
                menu = menu.item(ui::menu_item(label).disabled(waits).on_click(
                    move |_, window, cx| {
                        let (way, ticket) = (way.clone(), ticket.clone());
                        this.update(cx, |this, cx| match way {
                            Move::Change(change) => this.change(change, window, cx),
                            Move::Cancel => {
                                cancel(
                                    &this.shell,
                                    &ticket.key,
                                    ticket.id,
                                    ticket.revision,
                                    window,
                                    cx,
                                );
                            }
                        })
                        .ok();
                    },
                ));
            }
            menu
        })
    }

    fn hand_off_menu(
        &self,
        ticket: &Ticket,
        to: Vec<(Party, SharedString)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let this = cx.entity().downgrade();
        let ticket = ticket.clone();
        ui::act_menu("Hand off", false, true, cx, move |mut menu, _, _| {
            for (party, name) in &to {
                let (this, ticket) = (this.clone(), ticket.clone());
                let (party, name) = (party.clone(), name.clone());
                menu = menu.item(ui::menu_item(name.clone()).on_click(move |_, window, cx| {
                    let (party, ticket) = (party.clone(), ticket.clone());
                    let question = Question {
                        title: format!("Hand {} to {name}", ticket.key).into(),
                        label: "Note",
                        hint: Some("What the next agent needs to know"),
                        verb: "Hand off",
                        doing: "Handing off the ticket",
                        written: String::new(),
                    };
                    this.update(cx, |this, cx| {
                        this.ask(question, &ticket, window, cx, move |note| {
                            TicketChange::HandOff {
                                to: party.clone(),
                                note,
                            }
                        });
                    })
                    .ok();
                }));
            }
            menu
        })
    }

    /// What is wanted, how to tell it is done, and what was said about it.
    fn left(&self, view: &TicketView, cx: &mut Context<Self>) -> Div {
        let c = Colors::of(cx);
        let ticket = &view.ticket;
        let ready = !self.busy && self.shell.gateway.read(cx).ready();
        let mut column = div().flex().flex_col().gap_4().flex_1().min_w_0();
        // An agent waits on the user's words: they come first.
        let answering = ticket.waiting == Some(WaitingOn::User) && ticket.owner != Party::User;
        if answering {
            column = column.child(self.comment(ticket, answering, ready, cx));
        }
        if !ticket.brief.trim().is_empty() {
            column = column.child(section(
                "Brief",
                None,
                div().text_sm().child(
                    TextView::markdown("ticket-brief", ticket.brief.clone()).selectable(true),
                ),
                cx,
            ));
        }
        if !view.children.is_empty() {
            let mut chips = div().flex().flex_wrap().gap_2();
            for (status, count) in &view.children {
                chips = chips.child(ui::chip(
                    format!("{count} {}", status.label().to_lowercase()),
                    status_tone(*status),
                    cx,
                ));
            }
            column = column.child(section("Its tickets", None, chips, cx));
        }
        let checked = ticket
            .acceptance
            .iter()
            .filter(|criterion| criterion.check.is_some())
            .count();
        if ticket.status.is_open() || !ticket.acceptance.is_empty() {
            let mut rows = div().flex().flex_col();
            for criterion in &ticket.acceptance {
                rows = rows.child(self.criterion(ticket, criterion, ready, cx));
            }
            if ticket.status.is_open() {
                rows = rows.child(div().flex().pt_1().child(ui::button(
                    ticket.id,
                    "Add criterion",
                    ButtonVariant::Secondary,
                    ready,
                    cx.listener({
                        let ticket = ticket.clone();
                        move |this, _, window, cx| {
                            let question = Question {
                                title: "Add an acceptance criterion".into(),
                                label: "Criterion",
                                hint: None,
                                verb: "Add criterion",
                                doing: "Adding a criterion",
                                written: String::new(),
                            };
                            this.ask(question, &ticket, window, cx, TicketChange::AddCriterion);
                        }
                    }),
                )));
            }
            let all = ticket.acceptance.len();
            let left = checked < all && ticket.status == TicketStatus::Review;
            let note = match left {
                true => format!("{checked} of {all} checked. Check the rest to approve."),
                false => format!("{checked} of {all} checked"),
            };
            let note = (all > 0).then_some(note);
            column = column.child(section("Acceptance criteria", note, rows, cx));
        }
        if !answering {
            column = column.child(self.comment(ticket, answering, ready, cx));
        }
        let now = ui::now();
        let agents = self.agents.value.as_ref();
        let more = self.history.last().is_some_and(|entry| entry.seq > 1);
        let mut entries = div().flex().flex_col().gap_1p5();
        for entry in &self.history {
            let latest = self.posts.value.iter().flatten();
            let posts: BTreeMap<Id, &WatcherPost> = (self.older_posts.iter())
                .chain(latest)
                .filter(|post| post.seq == entry.seq)
                .map(|post| (post.watcher, post))
                .collect();
            entries = entries.child(
                div()
                    .flex()
                    .gap_2()
                    .text_sm()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(c.text)
                            .child(ticket_entry(entry, agents)),
                    )
                    .child(
                        ui::small(
                            format!("{} · {}", actor_name(&entry.by, agents), ago(now, entry.at)),
                            cx,
                        )
                        .flex_none(),
                    ),
            );
            for post in posts.into_values() {
                let (tone, words) = post_outcome(post);
                entries = entries.child(ui::small(words, cx).pl_3().text_color(tone.text(&c)));
            }
        }
        if more {
            entries = entries.child(div().flex().child(ui::button(
                ticket.id,
                "Show older",
                ButtonVariant::Ghost,
                !self.reading_older,
                cx.listener(|this, _, _, cx| this.read_older(cx)),
            )));
        }
        column.child(section("History", None, entries, cx))
    }

    fn comment(
        &self,
        ticket: &Ticket,
        answering: bool,
        ready: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let says = !forms::written_text(&self.comment, cx).is_empty();
        let title = if answering { "Your answer" } else { "Comment" };
        let mut buttons = div().flex().gap_2();
        if answering {
            buttons = buttons.child(ui::button(
                ticket.id,
                "Answer and hand back",
                ButtonVariant::Primary,
                ready && says,
                cx.listener(|this, _, window, cx| {
                    let words = forms::written_text(&this.comment, cx);
                    let changes = vec![
                        TicketChange::Comment(words),
                        TicketChange::Status(StatusChange::Ready),
                    ];
                    this.make(changes, window, cx);
                }),
            ));
        }
        let buttons = buttons.child(ui::button(
            ticket.id,
            "Add comment",
            ButtonVariant::Secondary,
            ready && says,
            cx.listener(|this, _, window, cx| {
                let words = forms::written_text(&this.comment, cx);
                this.change(TicketChange::Comment(words), window, cx);
            }),
        ));
        let field = Textarea::new(&self.comment).aria_label(title);
        section(
            title,
            None,
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(ui::text_frame().child(ui::filled(title, field)))
                .child(buttons),
            cx,
        )
    }

    fn criterion(
        &self,
        ticket: &Ticket,
        criterion: &Criterion,
        ready: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let c = Colors::of(cx);
        let id = criterion.id;
        let (icon, color, state) = if criterion.check.is_some() {
            (IconName::Success, c.success_text, "Checked")
        } else {
            (IconName::Minus, c.muted, "Not checked")
        };
        let evidence = criterion.check.as_ref().map(|check| {
            let who = actor_name(&check.by, self.agents.value.as_ref());
            format!("{who}: {}", check.evidence)
        });
        let unchecked = criterion.check.is_none();
        let words = criterion.text.clone();
        div()
            .flex()
            .items_start()
            .gap_2()
            .py_1()
            .text_sm()
            .child(
                div().pt_0p5().child(
                    Icon::new(SharedString::from(format!("criterion-{id}")), icon)
                        .size(IconSize::Sm)
                        .color(color)
                        .label(ui::name(state)),
                ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(criterion.text.clone())
                    .children(evidence.map(|words| ui::small(words, cx))),
            )
            .when(ticket.status.is_open() && unchecked, |row| {
                row.child(ui::button(
                    id,
                    "Check",
                    ButtonVariant::Secondary,
                    ready,
                    cx.listener({
                        let ticket = ticket.clone();
                        move |this, _, window, cx| {
                            let question = Question {
                                title: words.clone().into(),
                                label: "Evidence",
                                hint: Some("What was run or seen, and its result"),
                                verb: "Check",
                                doing: "Checking a criterion",
                                written: String::new(),
                            };
                            this.ask(question, &ticket, window, cx, move |evidence| {
                                TicketChange::Check {
                                    criterion: id,
                                    evidence,
                                }
                            });
                        }
                    }),
                ))
            })
            .when(ticket.status.is_open(), |row| {
                row.child(ui::button(
                    id,
                    "Remove",
                    ButtonVariant::Ghost,
                    ready,
                    cx.listener(move |this, _, window, cx| {
                        this.change(TicketChange::RemoveCriterion(id), window, cx);
                    }),
                ))
            })
    }

    /// The facts beside the work: who, how urgent, what it hangs on, and
    /// everyone who held it.
    fn right(&self, view: &TicketView, cx: &mut Context<Self>) -> Div {
        let ticket = &view.ticket;
        let gateway = self.shell.gateway.read(cx);
        let ready = !self.busy && gateway.ready();
        let snapshot = gateway.snapshot.clone();
        let agents = self.agents.value.as_ref();
        let now = ui::now();
        let mut facts = vec![];
        let mut fact = |label: &'static str, value: AnyElement, cx: &App| {
            facts.push(ui::fact(label, value, cx));
        };
        fact(
            "Held by",
            holder("held", &ticket.assignee, agents, cx).into_any_element(),
            cx,
        );
        let mut parties = holders(&snapshot, ticket.project, agents);
        if !parties.contains(&ticket.owner) {
            parties.push(ticket.owner.clone());
        }
        // A run works an active ticket: it is handed off instead.
        let settable = ready && ticket.status.is_open() && ticket.status != TicketStatus::Active;
        let owner = if settable {
            let this = cx.entity().downgrade();
            div()
                .flex()
                .child(ui::choice(
                    "Owner",
                    &ticket.owner,
                    named(&parties, agents),
                    move |to, window, cx| {
                        this.update(cx, |this, cx| {
                            this.change(TicketChange::Assign { to }, window, cx);
                        })
                        .ok();
                    },
                ))
                .into_any_element()
        } else {
            holder("owner", &ticket.owner, agents, cx).into_any_element()
        };
        fact("Owner", owner, cx);
        let priority = if ready && ticket.status.is_open() {
            let this = cx.entity().downgrade();
            let edit = TicketEdit {
                title: ticket.title.clone(),
                brief: ticket.brief.clone(),
                priority: ticket.priority,
                parent: ticket.parent,
                depends_on: ticket.depends_on.clone(),
                links: ticket.links.clone(),
            };
            div().flex().child(ui::choice(
                "Priority",
                &ticket.priority,
                TicketPriority::ALL.map(|p| (p, p.label().into())).to_vec(),
                move |priority, window, cx| {
                    let edit = TicketEdit {
                        priority,
                        ..edit.clone()
                    };
                    this.update(cx, |this, cx| {
                        this.change(TicketChange::Edit(edit), window, cx);
                    })
                    .ok();
                },
            ))
        } else {
            div().flex().child(ui::chip(
                ticket.priority.label(),
                priority_tone(ticket.priority),
                cx,
            ))
        };
        fact("Priority", priority.into_any_element(), cx);
        fact(
            "Asked for by",
            div()
                .child(requester_name(&ticket.requester, agents))
                .into_any_element(),
            cx,
        );
        if let Some(parent) = ticket.parent {
            fact("Part of", self.other(parent, cx), cx);
        }
        if !ticket.depends_on.is_empty() {
            let rows: Vec<_> = ticket
                .depends_on
                .iter()
                .map(|other| self.other(*other, cx))
                .collect();
            fact(
                "Waits for",
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(rows)
                    .into_any_element(),
                cx,
            );
        }
        if !ticket.links.is_empty() {
            let mut links = div().flex().flex_col().gap_1();
            for (at, link) in ticket.links.iter().enumerate() {
                let target = link.target().to_owned();
                let web = target.starts_with("https://") || target.starts_with("http://");
                links = links.child(
                    div()
                        .id(SharedString::from(format!("ticket-link-{at}")))
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .child(ui::small(link_kind(link), cx))
                        .child(div().truncate().child(target.clone()))
                        .when(web, |row| {
                            row.pressable(cx)
                                .text_color(Colors::of(cx).accent_text)
                                .on_click(move |_: &ClickEvent, _, cx| cx.open_url(&target))
                        }),
                );
            }
            fact("Links", links.into_any_element(), cx);
        }
        div()
            .flex()
            .flex_col()
            .gap_3()
            .flex_none()
            .w(px(270.))
            .children(facts)
            .children(leases::any(&self.lent, cx))
            .child(self.trail(now, cx))
    }

    /// Another ticket by its key and title, which opens it.
    fn other(&self, id: Id, cx: &mut Context<Self>) -> AnyElement {
        let known = self.ties().into_iter().find(|(tied, _)| *tied == id);
        let words = known.map_or_else(|| UNNAMED.into(), |(_, words)| words);
        div()
            .id(SharedString::from(format!("other-ticket-{id}")))
            .pressable(cx)
            .text_color(Colors::of(cx).accent_text)
            .truncate()
            .child(words)
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                open(&this.shell, id, window, cx);
            }))
            .into_any_element()
    }

    fn trail(&self, now: u64, cx: &mut Context<Self>) -> Div {
        let c = Colors::of(cx);
        let agents = self.agents.value.as_ref();
        let mut steps = div().flex().flex_col().gap_2();
        if let Some(report) = &self.trail.failure {
            steps = steps.child(ui::problem("The trail was not read", report, cx));
        }
        let trail = self.trail.value.as_ref();
        for (at, step) in trail.iter().flat_map(|trail| &trail.steps).enumerate() {
            let held = match step.held_for {
                Some(seconds) => format!("held {}", duration(seconds)),
                None => format!("for {}", duration(now.saturating_sub(step.since))),
            };
            let current = step.held_for.is_none();
            let conversation = step.conversation;
            steps = steps.child(
                div()
                    .id(SharedString::from(format!("trail-{at}")))
                    .pl_2()
                    .border_l_2()
                    .border_color(if current { c.accent } else { c.border })
                    .text_sm()
                    .child(holder(format!("trail-{at}"), &step.holder, agents, cx))
                    .child(ui::small(
                        format!("{}, {held}", sentence_case(step.how.label())),
                        cx,
                    ))
                    .children(step.note.clone().map(|note| div().text_xs().child(note)))
                    .when_some(conversation, |row, conversation| {
                        row.child(div().flex().child(ui::button(
                            at,
                            "Open conversation",
                            ButtonVariant::Ghost,
                            true,
                            cx.listener(move |this, _, window, cx| {
                                window.close_all_dialogs(cx);
                                this.shell.go(Place::Chat(Some(conversation)), window, cx);
                            }),
                        )))
                    }),
            );
        }
        section("Who has held it", None, steps, cx)
    }
}

/// Ask why, then cancel a ticket.
pub fn cancel(shell: &Shell, key: &str, id: Id, revision: u64, window: &mut Window, cx: &mut App) {
    let question = Question {
        title: format!("Cancel {key}").into(),
        label: "Reason",
        hint: None,
        verb: "Cancel ticket",
        doing: "Cancelling the ticket",
        written: String::new(),
    };
    forms::ask(question, &shell.gateway, window, cx, move |reason| {
        Command::ChangeTicket {
            id,
            expected_revision: Some(revision),
            change: TicketChange::Status(StatusChange::Cancel { reason }),
        }
    });
}

/// A titled part of the dialog.
fn section(title: &'static str, note: Option<String>, body: impl IntoElement, cx: &App) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1p5()
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .children(note.map(|note| ui::small(note, cx))),
        )
        .child(body)
}

impl Render for TicketDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh(cx);
        let Some(view) = self.ticket.value.clone() else {
            return match &self.ticket.failure {
                Some(report) => ui::problem("The ticket was not read", report, cx),
                None => ui::muted("Reading the ticket…", cx),
            };
        };
        if !std::mem::replace(&mut self.drawn, true) {
            dialogs::filled(window, cx);
        }
        let ticket = &view.ticket;
        let since = duration(ui::now().saturating_sub(ticket.status_since));
        let words = match &ticket.waiting {
            Some(on) => format!("{} · {since}", waiting_text(on)),
            None => format!("{} · {since}", ticket.status.label()),
        };
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(ui::status_pill(words, status_tone(ticket.status), cx))
                    .when(ticket.kind == TicketKind::Goal, |row| {
                        row.child(ui::chip("Goal", Tone::Accent, cx))
                    })
                    .child(div().flex_1())
                    .child(self.actions(ticket, cx)),
            )
            .children(
                self.failure
                    .as_ref()
                    .map(|report| ui::problem("Not changed", report, cx)),
            )
            .child(
                div()
                    .flex()
                    .gap_6()
                    .child(self.left(&view, cx))
                    .child(self.right(&view, cx)),
            )
    }
}
