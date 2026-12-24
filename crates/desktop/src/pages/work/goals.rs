//! A project's goals: each with its outcome, how much of its work is done,
//! and the status a person gives it.
use super::Work;
use crate::forms::{self, Form, Saving};
use crate::gateway::Gateway;
use crate::ui::{self, Colors, Pressable as _};
use a206_core::{Command, Goal, GoalDraft, GoalStatus, Id, Snapshot, WorkStatus};
use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Entity, FontWeight, SharedString, Window, div, px};

/// Open the form for a new goal of `project`, or for `goal`.
pub fn open_form(
    gateway: &Entity<Gateway>,
    project: Id,
    goal: Option<&Goal>,
    window: &mut Window,
    cx: &mut App,
) {
    let gateway = gateway.clone();
    let (title, heading) = match goal {
        Some(goal) => (goal.title.clone(), "Edit goal"),
        None => (String::new(), "New goal"),
    };
    let form = cx.new(|cx| GoalForm {
        gateway,
        project,
        goal: goal.cloned(),
        title: forms::line(title, "", window, cx),
        outcome: forms::text(
            goal.map(|goal| goal.outcome.clone()).unwrap_or_default(),
            3,
            window,
            cx,
        ),
        parent: goal.and_then(|goal| goal.parent),
        saving: Saving::default(),
    });
    let field = form.read(cx).title.clone();
    forms::open(heading, 520., form, window, cx);
    field.update(cx, |field, cx| field.focus(window, cx));
}

struct GoalForm {
    gateway: Entity<Gateway>,
    project: Id,
    /// The goal edited, as it was when this opened.
    goal: Option<Goal>,
    title: Entity<InputState>,
    outcome: Entity<TextareaState>,
    parent: Option<Id>,
    saving: Saving,
}

impl Form for GoalForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        forms::lacking([
            (!forms::written(&self.title, cx).is_empty(), "a title"),
            (
                !forms::written_text(&self.outcome, cx).is_empty(),
                "an outcome",
            ),
        ])
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let title = forms::written(&self.title, cx);
        let outcome = forms::written_text(&self.outcome, cx);
        let goal = self.goal.as_ref();
        let command = Command::SaveGoal {
            draft: GoalDraft {
                id: goal.map(|goal| goal.id),
                project: self.project,
                parent: self.parent,
                title,
                outcome,
                status: goal.map_or(GoalStatus::Active, |goal| goal.status),
            },
            expected_revision: goal.map(|goal| goal.revision),
        };
        let gateway = self.gateway.clone();
        forms::save(
            self,
            &gateway,
            "Saving the goal",
            command,
            window,
            cx,
            |_, _, _| {},
        );
    }
}

impl Render for GoalForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let own = self.goal.as_ref().map(|goal| goal.id);
        let mut parents = vec![(None, SharedString::from("None"))];
        let snapshot = self.gateway.read(cx).snapshot.clone();
        for goal in &snapshot.goals {
            if goal.project == self.project && Some(goal.id) != own {
                parents.push((Some(goal.id), goal.title.clone().into()));
            }
        }
        let this = cx.entity().downgrade();
        let parent = ui::choice("Part of", &self.parent, parents, move |parent, _, cx| {
            this.update(cx, |form, cx| {
                form.parent = parent;
                cx.notify();
            })
            .ok();
        });
        let verb = if own.is_some() { "Save" } else { "Add goal" };
        forms::fields()
            .child(forms::line_field("Title", None, &self.title, cx))
            .child(forms::text_field(
                "Outcome",
                Some("How you will know it is achieved"),
                &self.outcome,
                cx,
            ))
            .child(forms::beside(vec![("Part of", parent)], cx))
            .child(forms::footer(self, verb, cx))
    }
}

impl Work {
    /// The goals of `project` in a wrapping row of cards.
    pub(super) fn goal_cards(
        &self,
        snapshot: &Snapshot,
        project: Id,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let goals: Vec<&Goal> = snapshot
            .goals
            .iter()
            .filter(|goal| goal.project == project)
            .collect();
        if goals.is_empty() {
            return ui::muted("No goals yet", cx).into_any_element();
        }
        let cards: Vec<_> = goals
            .iter()
            .map(|goal| self.goal_card(goal, snapshot, cx))
            .collect();
        div()
            .flex()
            .flex_wrap()
            .gap_3()
            .children(cards)
            .into_any_element()
    }

    fn goal_card(&self, goal: &Goal, snapshot: &Snapshot, cx: &mut Context<Self>) -> AnyElement {
        let c = Colors::of(cx);
        let id = goal.id;
        let items = || {
            let of_goal = |item: &&a206_core::WorkItem| item.goal == Some(id);
            snapshot.work_items.iter().filter(of_goal)
        };
        let counted = items().filter(|item| item.status != WorkStatus::Cancelled);
        let total = counted.clone().count();
        let done = counted
            .filter(|item| item.status == WorkStatus::Done)
            .count();
        let parent = goal
            .parent
            .and_then(|parent| snapshot.goals.iter().find(|goal| goal.id == parent))
            .map(|parent| format!("Part of {}", parent.title));
        let this = cx.entity().downgrade();
        let current = goal.clone();
        let status = ui::choice(
            "Goal status",
            &goal.status,
            GoalStatus::ALL.map(|s| (s, s.label().into())).to_vec(),
            move |status, window, cx| {
                let goal = current.clone();
                let command = Command::SaveGoal {
                    draft: GoalDraft {
                        id: Some(goal.id),
                        project: goal.project,
                        parent: goal.parent,
                        title: goal.title.clone(),
                        outcome: goal.outcome,
                        status,
                    },
                    expected_revision: Some(goal.revision),
                };
                let what = format!("“{}” is not {}", goal.title, status.label().to_lowercase());
                this.update(cx, |this, cx| this.change(what, command, window, cx))
                    .ok();
            },
        );
        let edited = goal.clone();
        div()
            .id(SharedString::from(format!("goal-{id}")))
            .w(px(320.))
            .flex()
            .flex_col()
            .gap_1p5()
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(c.card_border)
            .bg(c.card)
            .pressable(cx)
            .hover(move |card| card.border_color(c.accent))
            .on_click(cx.listener(move |this, _, window, cx| {
                open_form(
                    &this.shell.gateway,
                    edited.project,
                    Some(&edited),
                    window,
                    cx,
                );
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        ui::clipped(goal.title.clone())
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    // The status has a click of its own.
                    .child(
                        div()
                            .id(SharedString::from(format!("goal-status-{id}")))
                            .on_click(|_, _, cx| cx.stop_propagation())
                            .child(status),
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(c.muted)
                    .line_clamp(2)
                    .child(goal.outcome.clone()),
            )
            .children(parent.map(|words| ui::small(words, cx).truncate()))
            .when(total > 0, |card| {
                let part = done as f32 / total as f32;
                card.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div().flex_1().h(px(6.)).rounded_full().bg(c.sunken).child(
                                div()
                                    .h_full()
                                    .w(gpui_kit::relative(part))
                                    .rounded_full()
                                    .bg(c.success),
                            ),
                        )
                        .child(ui::small(format!("{done} of {total} done"), cx)),
                )
            })
            .into_any_element()
    }
}
