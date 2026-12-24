//! One trigger or scheduled message in a dialog: what sets it off, what it
//! does, how each run went, and what the user can do with it.
use super::entry::{self, Entry};
use super::{SchedulesPage, trigger};
use crate::gateway::{self, Fresh};
use crate::pages::Shell;
use crate::tickets;
use crate::ui::{self, Colors, Tone};
use a206_core::schedule::{MAX_JOB_RUNS, format_interval};
use a206_core::scheduled::form::post_choices;
use a206_core::scheduled::{
    check_summary, delivery, filter_facts, firing_outcome, job_author, job_outcome, show_time,
    show_value, trigger_author,
};
use a206_core::triggers::{Firing, FiringOutcome, MAX_FIRINGS, TriggerAction, TriggerSource};
use a206_core::{
    Agents, Command, Delivery, ErrorReport, Id, JobKind, JobOutcome, JobRun, Reply, Snapshot, app,
    extension::Args, messengers::post_destinations,
};
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Div, Entity, SharedString, Window, div, px};
use jiff::tz::TimeZone;

/// One run, as the history shows it.
struct Past {
    id: Id,
    at: u64,
    outcome: (Tone, &'static str),
    /// What else to know: that it was late, how long it took.
    notes: Vec<String>,
    delivery: Option<(Tone, String)>,
    /// What was not done, and why.
    failures: Vec<(&'static str, ErrorReport)>,
    /// The ticket it opened or wrote on.
    ticket: Option<Id>,
}

/// The failure of posting a reply, if it failed.
fn unposted(delivery: Option<&Delivery>) -> Option<(&'static str, ErrorReport)> {
    match delivery {
        Some(Delivery::Failed(report)) => Some(("The reply was not posted", report.clone())),
        _ => None,
    }
}

fn took(at: u64, ended: Option<u64>) -> Option<String> {
    let seconds = ended?.saturating_sub(at);
    (seconds > 0).then(|| format!("took {}", format_interval(seconds)))
}

fn firing(firing: Firing, source: &TriggerSource) -> Past {
    let late = firing.late_by().filter(|late| *late > 0);
    let failure = match &firing.outcome {
        FiringOutcome::Failed(report) => Some(("It failed", report.clone())),
        FiringOutcome::Refused(report) => Some(("It was refused", report.clone())),
        _ => None,
    };
    Past {
        id: firing.id,
        at: firing.at,
        outcome: firing_outcome(&firing.outcome, source),
        notes: firing
            .by_hand
            .then(|| "started by you".to_owned())
            .into_iter()
            .chain(late.map(|late| format!("{} late", format_interval(late))))
            .chain(took(firing.at, firing.ended))
            .collect(),
        delivery: firing.delivery.as_ref().map(delivery),
        failures: failure
            .into_iter()
            .chain(unposted(firing.delivery.as_ref()))
            .collect(),
        ticket: match firing.outcome {
            FiringOutcome::Opened { ticket } | FiringOutcome::Updated { ticket } => Some(ticket),
            _ => None,
        },
    }
}

fn run(run: JobRun, kind: &JobKind) -> Past {
    let failure = match &run.outcome {
        JobOutcome::Refused(report) => Some(("It was not sent", report.clone())),
        _ => None,
    };
    Past {
        id: run.id,
        at: run.at,
        outcome: job_outcome(&run.outcome, kind),
        notes: took(run.at, run.ended).into_iter().collect(),
        delivery: run.delivery.as_ref().map(delivery),
        failures: failure
            .into_iter()
            .chain(unposted(run.delivery.as_ref()))
            .collect(),
        ticket: None,
    }
}

/// Ask before `entry` is removed.
pub fn ask_to_remove(
    entry: &Entry,
    window: &mut Window,
    cx: &mut App,
    act: impl Fn(&mut Window, &mut App) + 'static,
) {
    ui::confirm(
        format!("Remove “{}”?", entry.name()),
        "It never runs again, and its history goes with it.",
        "Remove",
        window,
        cx,
        act,
    );
}

pub struct Details {
    shell: Shell,
    /// The page beneath, which follows the triggers.
    page: Entity<SchedulesPage>,
    id: Id,
    past: Fresh<Vec<Past>>,
    /// The latest run and how many earlier ones settled, when the history
    /// was last asked for: no event tells of a scheduled message's runs.
    seen: Option<(Option<JobRun>, u64)>,
    busy: bool,
    failure: Option<(&'static str, ErrorReport)>,
}

pub fn open(
    shell: &Shell,
    page: &Entity<SchedulesPage>,
    entry: &Entry,
    window: &mut Window,
    cx: &mut App,
) {
    let (shell, page) = (shell.clone(), page.clone());
    let title = SharedString::from(entry.name().to_owned());
    let id = entry.id();
    let view = cx.new(|cx| {
        cx.observe(&page, |_, _, cx| cx.notify()).detach();
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        Details {
            shell,
            page,
            id,
            past: Fresh::default(),
            seen: None,
            busy: false,
            failure: None,
        }
    });
    window.open_dialog(cx, move |dialog, _, cx| {
        let title = view.read(cx).entry(cx).map_or_else(
            || title.clone(),
            |entry| SharedString::from(entry.name().to_owned()),
        );
        dialog
            .title(title)
            .w(px(720.))
            // Nothing in it is confirmed by Enter.
            .on_ok(|_, _, _| false)
            .child(view.clone())
    });
}

/// `label`, leading somewhere.
fn link(
    label: impl Into<SharedString>,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let label = label.into();
    div()
        .flex()
        .child(ui::button(
            "link",
            label,
            ButtonVariant::Secondary,
            true,
            move |_, window, cx| on_click(window, cx),
        ))
        .into_any_element()
}

/// Words the user wrote, set apart.
fn quote(text: &str, cx: &App) -> Option<Div> {
    let c = Colors::of(cx);
    let text = text.trim();
    (!text.is_empty()).then(|| {
        div()
            .px_3()
            .py_2()
            .rounded_md()
            .bg(c.subtle)
            .text_sm()
            .child(text.to_owned())
    })
}

/// The arguments a check gets.
fn arguments(args: &Args, cx: &App) -> Vec<Div> {
    args.iter()
        .map(|(name, value)| ui::fact(name.clone(), show_value(value), cx))
        .collect()
}

impl Details {
    /// What it is now, unless it was removed.
    fn entry(&self, cx: &App) -> Option<Entry> {
        let triggers = self.page.read(cx).triggers.value.iter().flatten();
        let mut found = triggers.filter(|trigger| trigger.id == self.id);
        if let Some(trigger) = found.next() {
            return Some(Entry::Trigger(Box::new(trigger.clone())));
        }
        let snapshot = &self.shell.gateway.read(cx).snapshot;
        let mut jobs = snapshot.jobs.iter();
        let job = jobs.find(|job| job.id == self.id)?;
        Some(Entry::Job(Box::new(job.clone())))
    }

    fn refresh(&mut self, entry: &Entry, cx: &mut Context<Self>) {
        if let Entry::Job(job) = entry {
            let now = Some((job.last.clone(), job.history));
            if self.seen != now {
                self.seen = now;
                self.past.again();
            }
        }
        let (gateway, entry) = (self.shell.gateway.clone(), entry.clone());
        gateway::keep_fresh_by(
            self,
            &gateway,
            |this| &mut this.past,
            |_, line| async move {
                match entry {
                    Entry::Trigger(trigger) => {
                        let id = trigger.id;
                        match line.ask(Command::TriggerFirings { id }).await? {
                            Reply::TriggerFirings(all) => Ok(all
                                .into_iter()
                                .map(|one| firing(one, &trigger.source))
                                .collect()),
                            _ => Err(gateway::unexpected("the trigger’s history")),
                        }
                    }
                    Entry::Job(job) => {
                        let id = job.id;
                        match line.ask(Command::JobRuns { id }).await? {
                            Reply::JobRuns(all) => {
                                Ok(all.into_iter().map(|one| run(one, &job.kind)).collect())
                            }
                            _ => Err(gateway::unexpected("the message’s history")),
                        }
                    }
                }
            },
            cx,
        );
    }

    /// Send `command`; `what` says what was not done should it be refused.
    fn change(
        &mut self,
        what: &'static str,
        command: Command,
        window: &Window,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Window, &mut Context<Self>) + 'static,
    ) {
        if std::mem::replace(&mut self.busy, true) {
            return;
        }
        self.failure = None;
        let gateway = self.shell.gateway.clone();
        gateway::change(
            &gateway,
            "Changing the schedule",
            command,
            window,
            cx,
            move |this, result, window, cx| {
                this.busy = false;
                match result {
                    Ok(_) => done(window, cx),
                    Err(report) => this.failure = Some((what, report)),
                }
            },
        );
        cx.notify();
    }

    fn actions(&self, entry: &Entry, cx: &mut Context<Self>) -> Div {
        let ready = !self.busy && self.shell.gateway.read(cx).ready();
        let id = entry.id();
        let act = |label: &'static str, what: &'static str, command: Command| {
            ui::button(
                id,
                label,
                ButtonVariant::Secondary,
                ready,
                cx.listener(move |this, _, window, cx| {
                    this.change(what, command.clone(), window, cx, |_, _| {});
                }),
            )
        };
        let pause = if entry.enabled() { "Pause" } else { "Resume" };
        let mut row = div()
            .flex()
            .gap_2()
            .child(act("Run now", "It was not started", entry.run()))
            .when(!entry.done(), |row| {
                row.child(act(pause, "It was not changed", entry.toggle()))
            });
        if let Entry::Trigger(edited) = entry {
            let edited = edited.clone();
            row = row.child(ui::button(
                id,
                "Edit",
                ButtonVariant::Secondary,
                ready,
                cx.listener(move |this, _, window, cx| {
                    trigger::open(&this.shell, Some(&edited), window, cx);
                }),
            ));
        }
        let removed = entry.clone();
        row.child(ui::button(
            id,
            "Remove…",
            ButtonVariant::Ghost,
            ready,
            cx.listener(move |_, _, window, cx| {
                let this = cx.entity().downgrade();
                let command = removed.remove();
                ask_to_remove(&removed, window, cx, move |window, cx| {
                    let command = command.clone();
                    this.update(cx, |this, cx| {
                        this.change("It was not removed", command, window, cx, |window, cx| {
                            window.close_dialog(cx);
                        });
                    })
                    .ok();
                });
            }),
        ))
    }

    /// Lead out of the dialog to `place`.
    fn lead(&self, label: impl Into<SharedString>, place: app::Place, id: String) -> AnyElement {
        let shell = self.shell.clone();
        link(label, move |window, cx| {
            window.close_dialog(cx);
            shell.show(place, Some(&id), window, cx);
        })
    }

    /// The conversation it writes to, which opens on a click.
    fn conversation(&self, id: Id, snapshot: &Snapshot) -> AnyElement {
        let title = entry::conversation(id, snapshot);
        if snapshot.thread(id).is_none() {
            return div().child(title).into_any_element();
        }
        self.lead(title, app::Place::Conversation, id.to_string())
    }

    /// What it does when it runs.
    fn does(&self, entry: &Entry, snapshot: &Snapshot, cx: &mut Context<Self>) -> Div {
        let body = div().flex().flex_col().gap_3();
        match entry {
            Entry::Trigger(trigger) => match &trigger.action {
                TriggerAction::OpenTicket { template, coalesce } => {
                    let kind = template.kind.label();
                    let mut chips = vec![kind.into(), template.priority.label().into()];
                    let criteria = template.acceptance.len();
                    if criteria > 0 {
                        chips.push(ui::count(criteria, "criterion", "criteria").into());
                    }
                    body.child(ui::fact(
                        "Opens a ticket",
                        SharedString::from(template.title.clone()),
                        cx,
                    ))
                    .children(quote(&template.brief, cx))
                    .child(ui::chips(chips, Tone::Neutral, cx))
                    .when(*coalesce, |body| {
                        body.child(ui::small(
                            "While that ticket is open, it comments on it instead.",
                            cx,
                        ))
                    })
                    .children(trigger.opened.map(|id| {
                        let shell = self.shell.clone();
                        link("Open its ticket", move |window, cx| {
                            tickets::dialog::open(&shell, id, window, cx);
                        })
                    }))
                }
                TriggerAction::SendMessage {
                    conversation,
                    text,
                    deliver_to,
                } => body
                    .child(ui::fact(
                        "Messages",
                        self.conversation(*conversation, snapshot),
                        cx,
                    ))
                    .children(quote(text, cx))
                    .children(deliver_to.clone().map(|to| {
                        ui::fact("Replies are also posted to", SharedString::from(to), cx)
                    })),
            },
            Entry::Job(job) => {
                let heartbeat = job.kind == JobKind::Heartbeat;
                let body = body
                    .child(ui::fact(
                        "Messages",
                        self.conversation(job.thread, snapshot),
                        cx,
                    ))
                    .when(heartbeat, |body| {
                        body.child(ui::muted(
                            "The checklist in HEARTBEAT.md of the conversation’s project.",
                            cx,
                        ))
                    });
                let body = match &job.kind {
                    JobKind::Trigger {
                        extension,
                        trigger,
                        args,
                    } => body
                        .child(ui::muted(
                            check_summary(&snapshot.plugins, extension, trigger),
                            cx,
                        ))
                        .children(arguments(args, cx)),
                    _ => body,
                };
                body.children(quote(&job.text, cx)).child(ui::fact(
                    if heartbeat {
                        "Post replies that need attention to"
                    } else {
                        "Post replies to"
                    },
                    self.posting(job.id, job.deliver_to.clone(), snapshot, cx),
                    cx,
                ))
            }
        }
    }

    /// Where a scheduled message's replies are posted too.
    fn posting(
        &self,
        id: Id,
        current: Option<String>,
        snapshot: &Snapshot,
        cx: &mut Context<Self>,
    ) -> Div {
        let offered = post_destinations(&snapshot.settings.messengers);
        let options = post_choices(&offered, current.as_deref())
            .into_iter()
            .map(|(to, label)| (to, label.into()))
            .collect();
        let this = cx.entity().downgrade();
        div().flex().child(ui::choice(
            "Post replies to",
            &current,
            options,
            move |to, window, cx| {
                this.update(cx, |this, cx| {
                    let command = Command::SetJobDelivery { id, to };
                    this.change("It was not changed", command, window, cx, |_, _| {});
                })
                .ok();
            },
        ))
    }

    fn facts(&self, entry: &Entry, snapshot: &Snapshot, agents: Option<&Agents>, cx: &App) -> Div {
        let mut facts = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(ui::fact("When", entry.when(snapshot), cx))
            .child(ui::fact("Next", entry.next_words(), cx));
        let Entry::Trigger(trigger) = entry else {
            return facts;
        };
        match &trigger.source {
            TriggerSource::TicketEvent { filter, .. } => {
                for (what, value) in filter_facts(filter, agents) {
                    facts = facts.child(ui::fact(what, value, cx));
                }
            }
            TriggerSource::ExtensionCheck { args, .. } => {
                facts = facts.children(arguments(args, cx));
            }
            _ => {}
        }
        let who = entry.to(snapshot, agents);
        facts.child(ui::fact(
            "Works for",
            self.lead(who, app::Place::Agent, trigger.agent.clone()),
            cx,
        ))
    }

    fn history(&self, entry: &Entry, cx: &App) -> Div {
        let zone = TimeZone::system();
        let Some(past) = &self.past.value else {
            return match &self.past.failure {
                Some(report) => ui::problem("Its history was not read", report, cx),
                None => ui::muted("Reading…", cx),
            };
        };
        if past.is_empty() {
            return ui::muted("It has not run yet.", cx);
        }
        let mut rows = div().flex().flex_col().gap_2();
        for one in past {
            let (tone, label) = one.outcome;
            let mut row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .text_sm()
                .child(show_time(one.at, &zone))
                .child(ui::chip(label, tone, cx));
            if let Some((tone, label)) = &one.delivery {
                row = row.child(ui::chip(label.clone(), *tone, cx));
            }
            if !one.notes.is_empty() {
                row = row.child(ui::small(one.notes.join(", "), cx));
            }
            if let Some(ticket) = one.ticket {
                let shell = self.shell.clone();
                row = row.child(ui::button(
                    one.id,
                    "Ticket",
                    ButtonVariant::Ghost,
                    true,
                    move |_, window, cx| tickets::dialog::open(&shell, ticket, window, cx),
                ));
            }
            rows = rows.child(row).children(
                one.failures
                    .iter()
                    .map(|(what, report)| ui::problem(what, report, cx)),
            );
        }
        let kept = match entry {
            Entry::Trigger(_) => MAX_FIRINGS,
            Entry::Job(_) => MAX_JOB_RUNS,
        };
        // Older ones are gone, not hidden.
        rows.when(past.len() >= kept, |rows| {
            rows.child(ui::small(format!("Only the latest {kept} are kept."), cx))
        })
    }
}

impl Render for Details {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(entry) = self.entry(cx) else {
            return ui::muted("It was removed.", cx);
        };
        self.refresh(&entry, cx);
        let snapshot = self.shell.gateway.read(cx).snapshot.clone();
        let agents = self.page.read(cx).agents.value.clone();
        let (tone, state) = entry.state();
        let (_, kind) = entry.kind();
        let author = match &entry {
            Entry::Trigger(trigger) => trigger_author(&trigger.author, agents.as_ref()),
            Entry::Job(job) => job_author(&job.author).to_owned(),
        };
        let facts = self.facts(&entry, &snapshot, agents.as_ref(), cx);
        let does = self.does(&entry, &snapshot, cx);
        let actions = self.actions(&entry, cx);
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(ui::status_pill(state, tone, cx))
                    .child(ui::chip(kind, Tone::Neutral, cx))
                    .child(ui::small(author, cx)),
            )
            .children(
                self.failure
                    .as_ref()
                    .map(|(what, report)| ui::problem(what, report, cx)),
            )
            .child(
                div()
                    .flex()
                    .gap_6()
                    .child(div().flex_1().min_w_0().child(facts))
                    .child(div().flex_1().min_w_0().child(does)),
            )
            .child(actions)
            .child(ui::card("History", self.history(&entry, cx), cx))
    }
}
