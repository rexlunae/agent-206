//! Schedules: what runs without being asked. Triggers act for an agent on a
//! clock, after a check, or when a ticket changes; scheduled messages go to
//! one conversation. One list shows both, soonest first.
mod args;
mod details;
mod entry;
mod message;
mod trigger;
mod when;

use crate::gateway::{self, Fresh, Line};
use crate::pages::Shell;
use crate::ui::{self, Colors, Pressable as _, Shades as _};
use a206_core::scheduled::Waits;
use a206_core::triggers::Trigger;
use a206_core::{Agents, Command, ErrorReport, Reply, Snapshot};
use entry::Entry;
use future_css_gpui::IconName;
use future_css_gpui::components::{EmptyState, Icon, IconSize};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, ClickEvent, Context, FontWeight, SharedString, Window, div, px};

pub use message::open as schedule_message;

/// Pages read before the list stops: far past the most triggers a gateway
/// keeps, so one that kept answering would not loop forever.
const MOST_PAGES: usize = 64;

/// Every trigger the gateway keeps, read page by page.
async fn all_triggers(line: Line) -> Result<Vec<Trigger>, ErrorReport> {
    let mut all = Vec::new();
    let mut after = None;
    for _ in 0..MOST_PAGES {
        let project = None;
        let Reply::Triggers(page) = line.ask(Command::Triggers { project, after }).await? else {
            return Err(gateway::unexpected("the triggers"));
        };
        all.extend(page.triggers);
        match page.next {
            Some(next) => after = Some(next),
            None => return Ok(all),
        }
    }
    Err(gateway::unexpected("a last page of triggers"))
}

pub struct SchedulesPage {
    shell: Shell,
    /// Triggers are not in the snapshot; the journal tells of their changes.
    triggers: Fresh<Vec<Trigger>>,
    agents: Fresh<Agents>,
}

impl SchedulesPage {
    pub fn new(shell: Shell, cx: &mut Context<Self>) -> Self {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        Self {
            shell,
            triggers: Fresh::default(),
            agents: Fresh::default(),
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let gateway = self.shell.gateway.clone();
        gateway::keep_fresh_by(
            self,
            &gateway,
            |this| &mut this.triggers,
            |_, line| all_triggers(line),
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
    }

    /// Everything there is, soonest first and what is off last.
    fn entries(&self, snapshot: &Snapshot) -> Vec<Entry> {
        let triggers = self.triggers.value.iter().flatten();
        let jobs = snapshot.jobs.iter();
        let mut entries: Vec<Entry> = triggers
            .map(|trigger| Entry::Trigger(Box::new(trigger.clone())))
            .chain(jobs.map(|job| Entry::Job(Box::new(job.clone()))))
            .collect();
        entries.sort_by_key(|entry| {
            let next = entry.next().unwrap_or(u64::MAX);
            (entry.waits(), next, entry.name().to_owned())
        });
        entries
    }

    fn row(
        &self,
        entry: &Entry,
        snapshot: &Snapshot,
        ready: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = Colors::of(cx);
        let id = entry.id();
        let (tone, _) = entry.state();
        let (icon, _) = entry.kind();
        let named = format!("schedule:{}", entry.name());
        let next = entry.next().map(ui::until).unwrap_or_default();
        let to = entry.to(snapshot, self.agents.value.as_ref());
        ui::row(format!("schedule-{id}"), cx)
            .debug_selector(move || named)
            .pressable(cx)
            .gap_3()
            .child(
                Icon::new(SharedString::from(format!("schedule-icon-{id}")), icon)
                    .size(IconSize::Sm)
                    .color(tone.text(&c))
                    .decorative(),
            )
            .child(
                div()
                    .w(px(200.))
                    .flex_none()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(entry.name().to_owned()),
            )
            .child(ui::clipped(entry.when(snapshot)).text_color(c.muted))
            .child(div().w(px(170.)).flex_none().truncate().child(to))
            .child(
                div().w(px(170.)).flex_none().flex().children(
                    entry
                        .latest()
                        .map(|(tone, label)| ui::chip(label, tone, cx)),
                ),
            )
            .child(
                div()
                    .w(px(60.))
                    .flex_none()
                    .text_right()
                    .text_color(c.muted)
                    .child(next),
            )
            .child(self.more(entry, ready, cx))
            .on_click(cx.listener({
                let entry = entry.clone();
                move |this, _: &ClickEvent, window, cx| {
                    let page = cx.entity();
                    details::open(&this.shell, &page, &entry, window, cx);
                }
            }))
            .into_any_element()
    }

    fn more(&self, entry: &Entry, ready: bool, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        let named = format!("more:{}", entry.name());
        let beside = SharedString::from(format!("schedule-more-{}", entry.id()));
        let entry = entry.clone();
        let menu = ui::more(named, ready, move |menu, _, _| {
            let act =
                |label: &'static str, act: fn(&Self, &Entry, &mut Window, &mut Context<Self>)| {
                    let (this, entry) = (this.clone(), entry.clone());
                    ui::menu_item(label).on_click(move |_, window, cx| {
                        this.update(cx, |this, cx| act(this, &entry, window, cx))
                            .ok();
                    })
                };
            let pause = if entry.enabled() { "Pause" } else { "Resume" };
            menu.item(act("Run now", |this, entry, _, cx| {
                this.shell.send("Running it now", entry.run(), cx);
            }))
            .when(!entry.done(), |menu| {
                menu.item(act(pause, |this, entry, _, cx| {
                    this.shell.send("Changing the schedule", entry.toggle(), cx);
                }))
            })
            .when(matches!(entry, Entry::Trigger(_)), |menu| {
                menu.item(act("Edit…", |this, entry, window, cx| {
                    if let Entry::Trigger(edited) = entry {
                        trigger::open(&this.shell, Some(edited), window, cx);
                    }
                }))
            })
            .item(act("Remove…", |this, entry, window, cx| {
                let (shell, command) = (this.shell.clone(), entry.remove());
                details::ask_to_remove(entry, window, cx, move |_, cx| {
                    shell.send("Removing it", command.clone(), cx);
                });
            }))
        });
        // The row beneath opens the details.
        div()
            .id(beside)
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(menu)
            .into_any_element()
    }

    /// The menu that adds a trigger or a scheduled message.
    fn add(&self, ready: bool, cx: &mut Context<Self>) -> AnyElement {
        let shell = self.shell.clone();
        ui::act_menu("New", true, ready, cx, move |menu, _, _| {
            let (for_agent, for_conversation) = (shell.clone(), shell.clone());
            menu.item(
                ui::menu_item("Trigger for an agent").on_click(move |_, window, cx| {
                    trigger::open(&for_agent, None, window, cx);
                }),
            )
            .item(
                ui::menu_item("Message to a conversation").on_click(move |_, window, cx| {
                    message::open(&for_conversation, None, window, cx);
                }),
            )
        })
    }
}

impl Render for SchedulesPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh(cx);
        let gateway = self.shell.gateway.read(cx);
        let (snapshot, ready) = (gateway.snapshot.clone(), gateway.ready());
        let entries = self.entries(&snapshot);
        let mut body = div().flex().flex_col().gap_4();
        if let Some(report) = &self.triggers.failure {
            body = body.child(ui::problem("The triggers were not read", report, cx));
        }
        if self.triggers.value.is_none() && self.triggers.failure.is_none() {
            body = body.child(ui::muted("Reading…", cx));
        } else if entries.is_empty() {
            body = body.child(
                EmptyState::new("schedules-empty", "Nothing is scheduled")
                    .icon(IconName::Calendar)
                    .description(
                        "Have an agent act on a schedule or when a ticket changes, or send a conversation a message at set times.",
                    ),
            );
        }
        for (waits, title) in [
            (Waits::Time, "Up next"),
            (Waits::Change, "On ticket changes"),
            (Waits::Nothing, "Paused and finished"),
        ] {
            let mut rows = div().flex().flex_col();
            let mut any = false;
            for entry in entries.iter().filter(|entry| entry.waits() == waits) {
                any = true;
                rows = rows.child(self.row(entry, &snapshot, ready, cx));
            }
            if any {
                body = body.child(ui::card(title, rows, cx));
            }
        }
        let add = self.add(ready, cx);
        ui::page(
            "schedules-page",
            IconName::Calendar,
            "Schedules",
            add,
            body,
            cx,
        )
    }
}
