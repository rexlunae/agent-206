//! The work board of a project: its tickets by status or by who holds them,
//! its goals and work items, and the conversations that carry them out.
mod goals;
mod items;
mod lanes;
mod reporting;
mod tickets;

use super::Shell;
use crate::forms;
use crate::gateway::{self, Crew, Fresh};
use crate::places::Place;
use crate::tickets::form::new_ticket;
use crate::ui::{self, Colors};
use crate::watchers::{self, About};
use a206_core::tickets::{Party, TicketPage};
use a206_core::{Agents, Command, ErrorReport, Id, Project, Snapshot};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, EmptyState};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, Div, Entity, SharedString, Window, div};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Tickets,
    Goals,
    Reporting,
}

/// How the ticket board groups its columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Group {
    Status,
    Holder,
}

/// Whose tickets the board shows (TKT-094).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Whose {
    Anyone,
    Holder(Party),
    /// Those of the agents a manager leads, by the manager's ID.
    Team(String),
}

impl Whose {
    fn has(&self, holder: &Party, agents: Option<&Agents>) -> bool {
        match self {
            Self::Anyone => true,
            Self::Holder(party) => party == holder,
            Self::Team(manager) => {
                let manager = agents.and_then(|agents| agents.get(manager));
                let team = manager.map_or(&[][..], |manager| manager.team());
                holder
                    .agent()
                    .is_some_and(|id| team.iter().any(|m| m == id))
            }
        }
    }
}

pub struct Work {
    shell: Shell,
    /// The project chosen; the first one while none is.
    project: Option<Id>,
    tab: Tab,
    group: Group,
    whose: Whose,
    /// Whether closed tickets show too.
    closed: bool,
    find: Entity<InputState>,
    /// How many pages of tickets are read.
    pages: u32,
    tickets: Fresh<TicketPage>,
    agents: Fresh<Agents>,
    /// The profiles and teams work items go to.
    crew: Fresh<Crew>,
    /// What was not done, and why.
    failure: Option<(SharedString, ErrorReport)>,
    /// Work items whose run is being started.
    starting: BTreeSet<Id>,
}

impl Work {
    pub fn new(shell: Shell, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        let find = forms::line("", "Find tickets", window, cx);
        cx.subscribe(&find, |this, _, event: &InputEvent, _| {
            if matches!(event, InputEvent::Change) {
                this.ask_anew();
            }
        })
        .detach();
        Self {
            shell,
            project: None,
            tab: Tab::Tickets,
            group: Group::Status,
            whose: Whose::Anyone,
            closed: false,
            find,
            pages: 1,
            tickets: Fresh::default(),
            agents: Fresh::default(),
            crew: Fresh::default(),
            failure: None,
            starting: BTreeSet::new(),
        }
    }

    /// Show the board of `project`.
    pub fn show(&mut self, project: Id, cx: &mut Context<Self>) {
        if self.project != Some(project) {
            self.project = Some(project);
            self.failure = None;
            self.whose = Whose::Anyone;
            self.pages = 1;
            self.tickets.forget();
        }
        cx.notify();
    }

    /// The project whose board is currently shown, falling back to the default.
    pub fn active_project(&self, cx: &gpui_kit::App) -> Option<Id> {
        crate::files::project_of(&self.shell, self.project, cx).map(|project| project.id)
    }

    /// The filter changed: read the first page of what matches it now, while
    /// the tickets shown stay.
    fn ask_anew(&mut self) {
        self.pages = 1;
        self.tickets.again();
    }

    /// Send a change made on the board; a refusal shows above it.
    fn change(
        &mut self,
        what: impl Into<SharedString>,
        command: Command,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let what = what.into();
        self.failure = None;
        let gateway = self.shell.gateway.clone();
        gateway::change(
            &gateway,
            "Changing the work board",
            command,
            window,
            cx,
            move |this, result, _, _| {
                this.tickets.again();
                if let Err(report) = result {
                    this.failure = Some((what, report));
                }
            },
        );
        cx.notify();
    }

    fn refresh(&mut self, project: Id, cx: &mut Context<Self>) {
        let gateway = self.shell.gateway.clone();
        gateway::keep_fresh(
            self,
            &gateway,
            |this| &mut this.agents,
            |_| Command::Agents,
            gateway::agents,
            cx,
        );
        match self.tab {
            Tab::Tickets => {
                let query = self.query(project, cx);
                gateway::keep_fresh_by(
                    self,
                    &gateway,
                    |this| &mut this.tickets,
                    |this, line| tickets::read_pages(line, query, this.pages),
                    cx,
                );
            }
            Tab::Goals => gateway::keep_fresh_by(
                self,
                &gateway,
                |this| &mut this.crew,
                |_, line| gateway::crew(line),
                cx,
            ),
            Tab::Reporting => {}
        }
    }

    /// The project choice and what the shown tab adds, in the page's header.
    fn actions(&self, snapshot: &Snapshot, project: &Project, cx: &mut Context<Self>) -> Div {
        let ready = self.shell.gateway.read(cx).ready();
        let id = project.id;
        let this = cx.entity().downgrade();
        let projects = snapshot
            .projects
            .iter()
            .map(|project| (project.id, SharedString::from(project.name.clone())))
            .collect();
        let mut actions = div().flex().items_center().gap_2().child(ui::choice(
            "Project",
            &id,
            projects,
            move |project, _, cx| {
                this.update(cx, |this, cx| this.show(project, cx)).ok();
            },
        ));
        match self.tab {
            Tab::Tickets => {
                actions = actions.child(ui::button(
                    id,
                    "New ticket",
                    ButtonVariant::Primary,
                    ready,
                    cx.listener(move |this, _, window, cx| {
                        let tickets = this.tickets.value.as_ref();
                        let open: Vec<_> = tickets
                            .iter()
                            .flat_map(|page| &page.tickets)
                            .filter(|ticket| ticket.status.is_open())
                            .cloned()
                            .collect();
                        let agents = this.agents.value.clone();
                        new_ticket(&this.shell.gateway, id, agents, &open, window, cx);
                    }),
                ));
            }
            Tab::Goals => {
                actions = actions
                    .child(ui::button(
                        id,
                        "New goal",
                        ButtonVariant::Secondary,
                        ready,
                        cx.listener(move |this, _, window, cx| {
                            goals::open_form(&this.shell.gateway, id, None, window, cx);
                        }),
                    ))
                    .child(ui::button(
                        id,
                        "New work item",
                        ButtonVariant::Primary,
                        ready,
                        cx.listener(move |this, _, window, cx| {
                            this.open_item(None, window, cx);
                        }),
                    ));
            }
            Tab::Reporting => {}
        }
        let shell = self.shell.clone();
        actions.child(ui::more("More", ready, move |menu, _, _| {
            menu.item(watchers::entry(&shell, About::Project(id)))
        }))
    }

    fn tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        ui::segmented(
            "work-tab",
            self.tab,
            &[
                (Tab::Tickets, "Tickets"),
                (Tab::Goals, "Goals & work items"),
                (Tab::Reporting, "Reporting tree"),
            ],
            move |tab, _, cx| {
                this.update(cx, |this, cx| {
                    this.tab = tab;
                    this.failure = None;
                    cx.notify();
                })
                .ok();
            },
            cx,
        )
    }
}

impl Render for Work {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let snapshot = self.shell.gateway.read(cx).snapshot.clone();
        let chosen = self.project;
        let project = snapshot
            .projects
            .iter()
            .find(|project| Some(project.id) == chosen)
            .or_else(|| snapshot.projects.first());
        let Some(project) = project else {
            let empty = EmptyState::new("work-empty", "No projects yet")
                .icon(IconName::Folder)
                .description("Tickets, goals and work items belong to a project.")
                .action(ui::button(
                    "work",
                    "Open Projects",
                    ButtonVariant::Primary,
                    true,
                    cx.listener(|this, _, window, cx| {
                        this.shell.go(Place::Projects, window, cx);
                    }),
                ));
            return ui::page("work-page", IconName::Check, "Work board", div(), empty, cx);
        };
        self.refresh(project.id, cx);
        let c = Colors::of(cx);
        let actions = self.actions(&snapshot, project, cx);
        let tools = match self.tab {
            Tab::Tickets => self.ticket_tools(&snapshot, project, cx),
            Tab::Goals | Tab::Reporting => div(),
        };
        let body = match self.tab {
            Tab::Tickets => self.ticket_board(&snapshot, project, cx),
            Tab::Goals => self.goals_and_items(&snapshot, project, cx),
            Tab::Reporting => self.reporting(&snapshot, project, cx),
        };
        let mut problems = div().flex().flex_col().gap_2().px_5();
        if let Some((what, report)) = &self.failure {
            problems = problems.child(ui::problem(what, report, cx));
        }
        let unread = match self.tab {
            Tab::Tickets => ("Tickets were not read", &self.tickets.failure),
            Tab::Goals => ("Agent profiles were not read", &self.crew.failure),
            Tab::Reporting => ("", &None),
        };
        if let (what, Some(report)) = unread {
            problems = problems.child(ui::problem(what, report, cx));
        }
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(c.canvas)
            .child(ui::page_header(IconName::Check, "Work board", actions, cx))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .px_5()
                    .py_3()
                    .child(self.tabs(cx))
                    .child(div().flex_1())
                    .child(tools),
            )
            .child(problems)
            .child(body)
    }
}
