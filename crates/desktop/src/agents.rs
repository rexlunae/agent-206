//! Agents: who does the work. The agents, the profiles a conversation can
//! delegate to and the teams of them are listed beside the one that shows.
mod access;
mod agent;
mod crew;
mod form;
mod migration;
pub mod starters;

use crate::gateway::{self, Crew, Fresh};
use crate::layout::{Column, Framed};
use crate::pages::Shell;
use crate::ui::{self, Colors, Tone};
use a206_core::migration::MigrationPlan;
use a206_core::{Agents, Command, ErrorReport, ProfileProblem, Reply};
use agent::AgentView;
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, EmptyState, Icon, IconSize};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ClickEvent, Context, Div, Entity, FontWeight, SharedString, Window, div, px,
};

/// Open the form for a new agent.
pub fn new_agent(page: &AgentsPage, window: &mut Window, cx: &mut Context<AgentsPage>) {
    form::open(page, None, window, cx);
}

/// What the page shows beside the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shown {
    Agent(String),
    Profile(String),
    Team(String),
}

pub struct AgentsPage {
    shell: Shell,
    /// What was chosen; the first agent until something is.
    shown: Option<Shown>,
    agents: Fresh<Agents>,
    crew: Fresh<Crew>,
    plan: Fresh<MigrationPlan>,
    view: Option<Entity<AgentView>>,
}

fn plan(reply: Reply) -> Result<MigrationPlan, ErrorReport> {
    match reply {
        Reply::Migration(plan) => Ok(*plan),
        _ => Err(gateway::unexpected("a migration plan")),
    }
}

impl AgentsPage {
    pub fn new(shell: Shell, cx: &mut Context<Self>) -> Self {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        Self {
            shell,
            shown: None,
            agents: Fresh::default(),
            crew: Fresh::default(),
            plan: Fresh::default(),
            view: None,
        }
    }

    pub fn show(&mut self, shown: Shown, cx: &mut Context<Self>) {
        self.shown = Some(shown);
        self.crew.again();
        cx.notify();
    }

    /// The agent ID currently open, including the default first agent fallback.
    pub fn active_agent(&self) -> Option<String> {
        match self.current() {
            Some(Shown::Agent(id)) => Some(id),
            _ => None,
        }
    }

    /// Agent, profile and team files are read, not followed: read them all
    /// again after one was saved or deleted, and when the page opens.
    pub fn reread(&mut self, cx: &mut Context<Self>) {
        self.agents.again();
        self.crew.again();
        self.plan.again();
        if let Some(view) = &self.view {
            view.update(cx, |view, cx| view.reread(cx));
        }
        cx.notify();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let gateway = self.shell.gateway.clone();
        gateway::keep_fresh(
            self,
            &gateway,
            |this| &mut this.agents,
            |_| Command::Agents,
            gateway::agents,
            cx,
        );
        gateway::keep_fresh_by(
            self,
            &gateway,
            |this| &mut this.crew,
            |_, line| gateway::crew(line),
            cx,
        );
        gateway::keep_fresh(
            self,
            &gateway,
            |this| &mut this.plan,
            |_| Command::MigrationPlan,
            plan,
            cx,
        );
    }

    /// Read the profiles and teams again, then go on with `then`.
    fn with_crew(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let gateway = self.shell.gateway.clone();
        gateway::read_first(
            self,
            &gateway,
            |this| &mut this.crew,
            |_, line| gateway::crew(line),
            window,
            cx,
            then,
        );
    }

    /// Read the plan again, then show it for review.
    fn review(&mut self, window: &Window, cx: &mut Context<Self>) {
        let gateway = self.shell.gateway.clone();
        gateway::read_first(
            self,
            &gateway,
            |this| &mut this.plan,
            |_, line| async move { line.ask(Command::MigrationPlan).await.and_then(plan) },
            window,
            cx,
            |this, window, cx| migration::review(this, window, cx),
        );
    }

    /// What shows now: what was chosen, or the first agent.
    fn current(&self) -> Option<Shown> {
        self.shown.clone().or_else(|| {
            let first = self.agents.value.as_ref()?.agents.first()?;
            Some(Shown::Agent(first.id.clone()))
        })
    }

    fn row(
        &self,
        shown: Shown,
        name: &str,
        mark: AnyElement,
        beside: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let current = self.current().as_ref() == Some(&shown);
        let (kind, id) = match &shown {
            Shown::Agent(id) => ("agent", id),
            Shown::Profile(id) => ("profile", id),
            Shown::Team(id) => ("team", id),
        };
        let selector = format!("{kind}:{name}");
        ui::list_row(format!("{kind}-{id}"), current, cx)
            .debug_selector(move || selector)
            .child(mark)
            .child(ui::clipped(name.to_owned()))
            .children(beside)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.show(shown.clone(), cx);
            }))
            .into_any_element()
    }

    fn list(&self, cx: &mut Context<Self>) -> Framed {
        let mut rows = div().flex().flex_col().py_1();
        rows = rows.child(ui::list_heading("Agents"));
        match &self.agents.value {
            None if self.agents.failure.is_none() => {
                rows = rows.child(div().px_3().child(ui::muted("Reading agents…", cx)));
            }
            Some(agents) if agents.agents.is_empty() => {
                rows = rows.child(div().px_3().child(ui::muted("None yet", cx)));
            }
            _ => {}
        }
        for agent in self.agents.value.iter().flat_map(|agents| &agents.agents) {
            let beside = if agent.disabled {
                ui::chip("Disabled", Tone::Warning, cx)
            } else {
                div().flex_none().text_xs().child(agent.function.label())
            };
            let mark = avatar(&agent.name, agent.avatar.as_deref(), px(20.), cx);
            rows = rows.child(self.row(
                Shown::Agent(agent.id.clone()),
                &agent.name,
                mark.into_any_element(),
                Some(beside.into_any_element()),
                cx,
            ));
        }
        rows = rows.children(unusable(
            self.agents.value.iter().flat_map(|agents| &agents.problems),
            cx,
        ));
        if let Some((profiles, teams)) = &self.crew.value {
            let icon = |id: &str, icon| {
                Icon::new(SharedString::from(format!("crew-icon-{id}")), icon)
                    .size(IconSize::Sm)
                    .decorative()
                    .into_any_element()
            };
            if !profiles.profiles.is_empty() || !profiles.problems.is_empty() {
                rows = rows.child(ui::list_heading("Helper profiles"));
            }
            for profile in &profiles.profiles {
                let mark = icon(&format!("profile-{}", profile.id), IconName::File);
                let shown = Shown::Profile(profile.id.clone());
                rows = rows.child(self.row(shown, &profile.name, mark, None, cx));
            }
            rows = rows.children(unusable(&profiles.problems, cx));
            if !teams.teams.is_empty() || !teams.problems.is_empty() {
                rows = rows.child(ui::list_heading("Teams"));
            }
            for team in &teams.teams {
                let mark = icon(&format!("team-{}", team.id), IconName::GitBranch);
                let shown = Shown::Team(team.id.clone());
                rows = rows.child(self.row(shown, &team.name, mark, None, cx));
            }
            rows = rows.children(unusable(&teams.problems, cx));
        }
        for (what, failure) in [
            ("Agents were not read", &self.agents.failure),
            ("Profiles and teams were not read", &self.crew.failure),
        ] {
            if let Some(report) = failure {
                rows = rows.child(div().p_2().child(ui::problem(what, report, cx)));
            }
        }
        rows = rows.children(self.offer(cx));
        ui::list_pane(Column::Agents, Some(self.add(cx)), None, rows, cx)
    }

    /// The menu that makes a new agent, profile or team.
    fn add(&self, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        let ready = self.shell.gateway.read(cx).ready();
        let new = move |menu: gpui_kit::component::menu::PopupMenu,
                        label: &'static str,
                        open: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            let this = this.clone();
            menu.item(ui::menu_item(label).on_click(move |_, window, cx| {
                this.update(cx, |this, cx| open(this, window, cx)).ok();
            }))
        };
        ui::act_menu("New", true, ready, cx, move |menu, _, _| {
            let menu = new(menu, "Agent", |this, window, cx| {
                form::open(this, None, window, cx);
            });
            let menu = new(menu, "Starter agents", |this, window, cx| {
                starters::open(&this.shell, window, cx);
            });
            let menu = new(menu, "Helper profile", |this, window, cx| {
                crew::open_profile(this, None, window, cx);
            });
            new(menu, "Team", |this, window, cx| {
                this.with_crew(window, cx, |this, window, cx| {
                    crew::open_team(this, None, window, cx);
                });
            })
        })
    }

    /// The offer to turn profiles, teams and older conversations into
    /// agents, while there is something to turn.
    fn offer(&self, cx: &mut Context<Self>) -> Option<Div> {
        let plan = self.plan.value.as_ref()?;
        let words = if !plan.is_empty() {
            "Profiles, teams and older conversations can become agents."
        } else if !plan.old_files.is_empty() {
            "Files of profiles and teams that became agents remain."
        } else {
            return None;
        };
        let c = Colors::of(cx);
        Some(
            div()
                .m_2()
                .p_3()
                .flex()
                .flex_col()
                .gap_2()
                .rounded_md()
                .bg(c.info_subtle)
                .text_color(c.info_text)
                .text_sm()
                .child(words)
                .child(div().flex().child(ui::button(
                    "migration",
                    "Review",
                    ButtonVariant::Secondary,
                    self.shell.gateway.read(cx).ready(),
                    cx.listener(|this, _, window, cx| this.review(window, cx)),
                ))),
        )
    }

    fn body(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let ready = self.shell.gateway.read(cx).ready();
        match self.current() {
            Some(Shown::Agent(id)) => {
                let view = match &self.view {
                    Some(view) if view.read(cx).id == id => view.clone(),
                    _ => {
                        let (shell, page) = (self.shell.clone(), cx.entity().downgrade());
                        cx.new(|cx| AgentView::new(shell, page, id, cx))
                    }
                };
                self.view = Some(view.clone());
                view.into_any_element()
            }
            Some(Shown::Profile(id)) => crew::profile(self, &id, cx),
            Some(Shown::Team(id)) => crew::team(self, &id, cx),
            None if self.agents.value.is_none() => div().into_any_element(),
            None => ui::page(
                "no-agents",
                IconName::User,
                "Agents",
                div(),
                EmptyState::new("agents-empty", "No agents yet")
                    .icon(IconName::User)
                    .description(
                        "An agent has a role and a model, and works on the projects you put it on.",
                    )
                    .action(
                        div()
                            .flex()
                            .gap_2()
                            .child(ui::button(
                                "agents",
                                "Starter agents…",
                                ButtonVariant::Primary,
                                ready,
                                cx.listener(|this, _, window, cx| {
                                    starters::open(&this.shell, window, cx);
                                }),
                            ))
                            .child(ui::button(
                                "agents",
                                "New agent…",
                                ButtonVariant::Secondary,
                                ready,
                                cx.listener(|this, _, window, cx| {
                                    form::open(this, None, window, cx);
                                }),
                            )),
                    ),
                cx,
            )
            .into_any_element(),
        }
    }
}

impl Render for AgentsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh(cx);
        let body = self.body(cx);
        div()
            .size_full()
            .flex()
            .child(self.list(cx))
            .child(div().flex_1().min_w_0().h_full().child(body))
    }
}

/// The files that could not be used, each with why.
fn unusable<'a>(problems: impl IntoIterator<Item = &'a ProfileProblem>, cx: &App) -> Vec<Div> {
    problems
        .into_iter()
        .map(|problem| {
            let what = format!("{} cannot be used", problem.file);
            div()
                .px_2()
                .py_1()
                .child(ui::problem(&what, &problem.error, cx))
        })
        .collect()
}

/// An agent's own glyph, or its initials, in a circle.
fn avatar(name: &str, glyph: Option<&str>, size: gpui_kit::Pixels, cx: &App) -> Div {
    let c = Colors::of(cx);
    let words = glyph.map_or_else(
        || {
            name.split_whitespace()
                .filter_map(|word| word.chars().next())
                .take(2)
                .flat_map(char::to_uppercase)
                .collect::<String>()
        },
        str::to_owned,
    );
    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(size)
        .rounded_full()
        .overflow_hidden()
        .bg(c.accent_subtle)
        .text_color(c.accent_text)
        .text_size(size * 0.45)
        .font_weight(FontWeight::SEMIBOLD)
        .child(words)
}

/// `chosen` in the order it was in, with what is new after it.
fn in_order<T: Clone + Ord>(before: &[T], mut chosen: std::collections::BTreeSet<T>) -> Vec<T> {
    let mut kept: Vec<T> = before
        .iter()
        .filter(|item| chosen.remove(item))
        .cloned()
        .collect();
    kept.extend(chosen);
    kept
}
