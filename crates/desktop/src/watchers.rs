//! Messenger notices: where the user hears that a ticket closed, waits on
//! them, failed or needs a review. One dialog, opened from a ticket, an
//! agent or a project, lists what is posted about it and adds more.
use crate::forms;
use crate::gateway::{self, Fresh};
use crate::pages::Shell;
use crate::ui::{self, Colors, Tone};
use a206_core::messengers::post_destinations;
use a206_core::tickets::Ticket;
use a206_core::watchers::{WatchEvent, WatchScope, Watcher, WatcherDraft};
use a206_core::words::sentence_case;
use a206_core::{Agents, Command, ErrorReport, Id, Reply, Snapshot};
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::WindowExt;
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Div, FontWeight, SharedString, Window, div, px};
use std::collections::BTreeSet;

/// What the notices are about.
#[derive(Clone)]
pub enum About {
    Ticket(Box<Ticket>),
    Agent(String),
    Project(Id),
}

impl About {
    fn scope(&self) -> WatchScope {
        match self {
            Self::Ticket(ticket) => WatchScope::Ticket(ticket.id),
            Self::Agent(agent) => WatchScope::Agent(agent.clone()),
            Self::Project(project) => WatchScope::Project(*project),
        }
    }

    /// Whether what `watcher` posts is about this too.
    fn hears(&self, watcher: &Watcher) -> bool {
        match self {
            Self::Ticket(ticket) => watcher.scope.covers(ticket),
            Self::Agent(_) | Self::Project(_) => watcher.scope == self.scope(),
        }
    }
}

/// Which tickets `scope` takes in.
fn covered(scope: &WatchScope, snapshot: &Snapshot, agents: Option<&Agents>) -> String {
    match scope {
        WatchScope::Ticket(_) => "This ticket".to_owned(),
        WatchScope::Agent(id) => {
            let agent = agents.and_then(|agents| agents.get(id));
            let name = agent.map_or(id.as_str(), |agent| agent.name.as_str());
            format!("Every ticket {name} owns or is assigned")
        }
        WatchScope::Project(id) => {
            let mut projects = snapshot.projects.iter();
            match projects.find(|project| project.id == *id) {
                Some(project) => format!("Every ticket of {}", project.name),
                None => "Every ticket of a project that no longer exists".to_owned(),
            }
        }
    }
}

struct Notices {
    shell: Shell,
    about: About,
    watchers: Fresh<Vec<Watcher>>,
    agents: Fresh<Agents>,
    destination: Option<String>,
    events: BTreeSet<WatchEvent>,
    busy: bool,
    failure: Option<(&'static str, ErrorReport)>,
}

/// The menu entry that opens the notices about `about`.
pub fn entry(shell: &Shell, about: About) -> PopupMenuItem {
    let shell = shell.clone();
    ui::menu_item("Messenger notices…")
        .on_click(move |_, window, cx| open(&shell, about.clone(), window, cx))
}

fn open(shell: &Shell, about: About, window: &mut Window, cx: &mut App) {
    let shell = shell.clone();
    let view = cx.new(|cx| {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        let messengers = &shell.gateway.read(cx).snapshot.settings.messengers;
        let only = match &post_destinations(messengers)[..] {
            [only] => Some(only.clone()),
            _ => None,
        };
        Notices {
            shell,
            about,
            watchers: Fresh::default(),
            agents: Fresh::default(),
            destination: only,
            events: WatchEvent::ALL.into(),
            busy: false,
            failure: None,
        }
    });
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title("Messenger notices")
            .w(px(560.))
            // Enter presses the button that has the focus, not the dialog.
            .on_ok(|_, _, _| false)
            .child(view.clone())
    });
}

fn watchers(reply: Reply) -> Result<Vec<Watcher>, ErrorReport> {
    match reply {
        Reply::Watchers(watchers) => Ok(watchers),
        _ => Err(gateway::unexpected("the messenger notices")),
    }
}

impl Notices {
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let gateway = self.shell.gateway.clone();
        gateway::keep_fresh(
            self,
            &gateway,
            |this| &mut this.watchers,
            |_| Command::Watchers,
            watchers,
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

    /// Send `command`, then read the notices again: the journal does not
    /// tell of their changes.
    fn change(
        &mut self,
        failed: &'static str,
        command: Command,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if std::mem::replace(&mut self.busy, true) {
            return;
        }
        self.failure = None;
        let gateway = self.shell.gateway.clone();
        gateway::change(
            &gateway,
            "Changing the messenger notices",
            command,
            window,
            cx,
            move |this: &mut Self, result, _, _| {
                this.busy = false;
                this.watchers.again();
                this.failure = result.err().map(|report| (failed, report));
            },
        );
        cx.notify();
    }

    fn row(&self, watcher: &Watcher, snapshot: &Snapshot, cx: &mut Context<Self>) -> Div {
        let id = watcher.id;
        let events = watcher.events.iter();
        let events = events.map(|event| SharedString::from(sentence_case(event.label())));
        let own = watcher.scope == self.about.scope();
        div()
            .flex()
            .items_center()
            .gap_3()
            .text_sm()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(watcher.destination.clone()),
                    )
                    .child(ui::chips(events, Tone::Neutral, cx))
                    .when(!own, |row| {
                        let agents = self.agents.value.as_ref();
                        row.child(ui::small(covered(&watcher.scope, snapshot, agents), cx))
                    }),
            )
            .when(own, |row| {
                row.child(ui::button(
                    id,
                    "Remove",
                    ButtonVariant::Ghost,
                    !self.busy && self.shell.gateway.read(cx).ready(),
                    cx.listener(move |this, _, window, cx| {
                        let command = Command::RemoveWatcher { id };
                        this.change("It was not removed", command, window, cx);
                    }),
                ))
            })
    }

    /// What is posted about it now.
    fn listed(&self, snapshot: &Snapshot, cx: &mut Context<Self>) -> AnyElement {
        let Some(all) = &self.watchers.value else {
            return match &self.watchers.failure {
                Some(report) => ui::problem("The notices were not read", report, cx),
                None => ui::muted("Reading…", cx),
            }
            .into_any_element();
        };
        let mut rows = div().flex().flex_col().gap_3();
        let heard: Vec<_> = all
            .iter()
            .filter(|watcher| self.about.hears(watcher))
            .collect();
        if heard.is_empty() {
            return ui::muted("Nothing is posted yet.", cx).into_any_element();
        }
        for watcher in heard {
            rows = rows.child(self.row(watcher, snapshot, cx));
        }
        rows.into_any_element()
    }

    /// The fields that add one.
    fn adding(&self, snapshot: &Snapshot, cx: &mut Context<Self>) -> Div {
        let destinations = post_destinations(&snapshot.settings.messengers);
        if destinations.is_empty() {
            return ui::muted(
                "No messenger can post yet: it takes a webhook, or a messenger with an allowed chat.",
                cx,
            );
        }
        let options = destinations
            .iter()
            .map(|to| (Some(to.clone()), to.clone().into()))
            .collect();
        let this = cx.entity().downgrade();
        let to = ui::choice("Post to", &self.destination, options, move |to, _, cx| {
            this.update(cx, |this, cx| {
                this.destination = to;
                cx.notify();
            })
            .ok();
        });
        let this = cx.entity().downgrade();
        let events = ui::checks(
            "when",
            WatchEvent::ALL.map(|event| (event, sentence_case(event.label()))),
            &self.events,
            move |event, on, _, cx| {
                this.update(cx, |this, cx| {
                    if on {
                        this.events.insert(event);
                    } else {
                        this.events.remove(&event);
                    }
                    cx.notify();
                })
                .ok();
            },
        );
        // One that was taken away since is no choice any more.
        let destination = self
            .destination
            .clone()
            .filter(|to| destinations.contains(to));
        let ready = !self.busy && self.shell.gateway.read(cx).ready();
        let draft = destination
            .filter(|_| !self.events.is_empty())
            .map(|destination| WatcherDraft {
                scope: self.about.scope(),
                destination,
                events: self.events.clone(),
            });
        forms::fields()
            .child(forms::field("Post to", None, div().flex().child(to), cx))
            .child(forms::field("When a ticket is", None, events, cx))
            .child(div().flex().justify_end().child(ui::button(
                "notices",
                "Add notice",
                ButtonVariant::Primary,
                ready && draft.is_some(),
                cx.listener(move |this, _, window, cx| {
                    let Some(draft) = draft.clone() else {
                        return;
                    };
                    let command = Command::AddWatcher { draft };
                    this.change("It was not added", command, window, cx);
                }),
            )))
    }
}

impl Render for Notices {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh(cx);
        let snapshot = self.shell.gateway.read(cx).snapshot.clone();
        let agents = self.agents.value.as_ref();
        let about = match &self.about {
            About::Ticket(ticket) => format!("{} · {}", ticket.key, ticket.title),
            other => covered(&other.scope(), &snapshot, agents),
        };
        let c = Colors::of(cx);
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(div().text_sm().text_color(c.muted).child(about))
            .children(
                self.failure
                    .as_ref()
                    .map(|(what, report)| ui::problem(what, report, cx)),
            )
            .child(self.listed(&snapshot, cx))
            .child(div().h(px(1.)).bg(c.border))
            .child(self.adding(&snapshot, cx))
    }
}
