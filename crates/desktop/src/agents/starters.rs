//! The starter agents: a team to begin with, which the user reads and edits
//! before any of them is added (AGT-071).
use crate::forms::{self, Form, Saving};
use crate::gateway::{self, Fresh};
use crate::models::{self, Models};
use crate::pages::Shell;
use crate::places::Place;
use crate::ui;
use a206_core::agents::starters;
use a206_core::{AgentDraft, AgentModel, Agents, Command};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::component::{Disableable as _, WindowExt as _};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, ClickEvent, Context, Div, Entity, SharedString, Window, div, px};

pub fn open(shell: &Shell, window: &mut Window, cx: &mut App) {
    let shell = shell.clone();
    let form = cx.new(|cx| Starters::new(shell, window, cx));
    forms::open("Starter agents", 760., form, window, cx);
}

/// One of them, as written so far.
struct Starter {
    draft: AgentDraft,
    /// What it is called in the list, whatever name it is given.
    label: SharedString,
    chosen: bool,
    added: bool,
    name: Entity<InputState>,
    role: Entity<TextareaState>,
    personality: Entity<TextareaState>,
}

struct Starters {
    shell: Shell,
    all: Vec<Starter>,
    /// The one that shows beside the list.
    shown: usize,
    /// The model they all start with.
    model: Option<AgentModel>,
    models: Models,
    /// The agents there are: those are not added again.
    agents: Fresh<Agents>,
    saving: Saving,
}

impl Starters {
    fn new(shell: Shell, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let snapshot = shell.gateway.read(cx).snapshot.clone();
        let model = AgentModel::suggested(&snapshot);
        let models = models::menu(
            &snapshot,
            model.as_ref(),
            "Not chosen yet",
            window,
            cx,
            |form: &mut Self, model, _, _| form.model = model,
        );
        let all = starters()
            .into_iter()
            .map(|draft| Starter {
                label: draft.name.clone().into(),
                chosen: true,
                added: false,
                name: forms::line(draft.name.clone(), "", window, cx),
                role: forms::text(draft.role.clone(), 4, window, cx),
                personality: forms::text(
                    draft.personality.clone().unwrap_or_default(),
                    3,
                    window,
                    cx,
                ),
                draft,
            })
            .collect();
        Self {
            shell,
            all,
            shown: 0,
            model,
            models,
            agents: Fresh::default(),
            saving: Saving::default(),
        }
    }

    /// Whether the user has it already.
    fn is_there(&self, starter: &Starter) -> bool {
        let agents = self.agents.value.as_ref();
        starter.added || agents.is_some_and(|agents| agents.get(&starter.draft.id).is_some())
    }

    /// The next one to add.
    fn next(&self) -> Option<usize> {
        self.all
            .iter()
            .position(|starter| starter.chosen && !self.is_there(starter))
    }

    /// `starter` as it is added: it names only agents that are there then.
    fn written(&self, starter: &Starter, cx: &App) -> AgentDraft {
        let will_be = |id: &String| {
            let mut all = self.all.iter();
            all.any(|other| other.draft.id == *id && (other.chosen || self.is_there(other)))
        };
        let mut draft = starter.draft.clone();
        draft.name = forms::written(&starter.name, cx);
        draft.role = forms::written_text(&starter.role, cx);
        let personality = forms::written_text(&starter.personality, cx);
        draft.personality = (!personality.is_empty()).then_some(personality);
        draft.model = self.model.clone();
        draft.routes.retain(will_be);
        draft.reviewers.retain(will_be);
        draft
    }

    /// Add the one `at`, then those after it.
    fn add(&mut self, at: usize, window: &Window, cx: &mut Context<Self>) {
        let command = Command::SaveAgent {
            draft: self.written(&self.all[at], cx),
            expected_digest: None,
        };
        let gateway = self.shell.gateway.clone();
        gateway::change(
            &gateway,
            "Adding the starter agents",
            command,
            window,
            cx,
            move |form, result, window, cx| {
                if let Err(report) = result {
                    form.shown = at;
                    form.saving.busy = false;
                    form.saving.failure = Some(report);
                    if form.all.iter().any(|starter| starter.added) {
                        form.shell.go(Place::Agents, window, cx);
                    }
                    return;
                }
                form.all[at].added = true;
                if let Some(next) = form.next() {
                    return form.add(next, window, cx);
                }
                form.saving.busy = false;
                window.close_dialog(cx);
                form.shell.go(Place::Agents, window, cx);
            },
        );
    }

    fn row(&self, at: usize, starter: &Starter, cx: &mut Context<Self>) -> AnyElement {
        let there = self.is_there(starter);
        let label = starter.label.clone();
        let (row, tick) = (format!("starter:{label}"), format!("add:{label}"));
        let checkbox = Checkbox::new(SharedString::from(tick.clone()))
            .checked(starter.chosen && !there)
            .disabled(there)
            .aria_label(SharedString::from(format!("Add {label}")))
            .on_click(cx.listener(move |form, on: &bool, _, cx| {
                form.all[at].chosen = *on;
                cx.notify();
            }));
        ui::list_row(row.clone(), self.shown == at, cx)
            .debug_selector(move || row)
            .child(ui::marked(tick, checkbox))
            .child(ui::clipped(label))
            .when(there, |row| row.child(ui::small("Added", cx).flex_none()))
            .on_click(cx.listener(move |form, _: &ClickEvent, _, cx| {
                form.shown = at;
                cx.notify();
            }))
            .into_any_element()
    }

    fn one(&self, starter: &Starter, cx: &App) -> Div {
        if self.is_there(starter) {
            let words = format!(
                "You have an agent with the ID “{}”. Edit it on the Agents page.",
                starter.draft.id
            );
            return div().child(ui::muted(words, cx));
        }
        forms::fields()
            .child(
                forms::line_field("Name", None, &starter.name, cx)
                    .child(ui::small(starter.draft.function.purpose(), cx)),
            )
            .child(forms::text_field(
                "Role",
                Some("What it is responsible for, and what it is not"),
                &starter.role,
                cx,
            ))
            .child(forms::text_field(
                "Personality",
                Some("Its voice and temperament"),
                &starter.personality,
                cx,
            ))
    }
}

impl Form for Starters {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        let mut chosen = self.all.iter().filter(|s| s.chosen && !self.is_there(s));
        let (mut named, mut described) = (true, true);
        for starter in chosen.clone() {
            named &= !forms::written(&starter.name, cx).is_empty();
            described &= !forms::written_text(&starter.role, cx).is_empty();
        }
        forms::lacking([
            (chosen.next().is_some(), "an agent to add"),
            (named, "a name for each"),
            (described, "a role for each"),
        ])
    }

    fn refused(&self) -> &'static str {
        "This agent was not added"
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(first) = self.next() else {
            return;
        };
        if !std::mem::replace(&mut self.saving.busy, true) {
            self.saving.failure = None;
            self.add(first, window, cx);
        }
    }
}

impl Render for Starters {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let gateway = self.shell.gateway.clone();
        gateway::keep_fresh(
            self,
            &gateway,
            |form| &mut form.agents,
            |_| Command::Agents,
            gateway::agents,
            cx,
        );
        let rows: Vec<_> = self
            .all
            .iter()
            .enumerate()
            .map(|(at, starter)| self.row(at, starter, cx))
            .collect();
        let words = "None of them may touch a project until you add it to one.";
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(ui::muted(words, cx))
            .child(
                div()
                    .flex()
                    .gap_4()
                    .child(
                        div()
                            .w(px(190.))
                            .flex_none()
                            .flex()
                            .flex_col()
                            .children(rows),
                    )
                    .child(
                        self.one(&self.all[self.shown], cx)
                            .flex_1()
                            .min_w_0()
                            .min_h(px(300.)),
                    ),
            )
            .child(forms::field(
                "Model",
                Some("They all start with it. Each can have its own later."),
                models::field("Model", &self.models),
                cx,
            ))
            .child(forms::footer(self, "Add agents", cx))
    }
}
