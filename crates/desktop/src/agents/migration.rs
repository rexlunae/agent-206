//! Turning helper profiles, teams and conversations from before agents into
//! agents: the gateway's plan, reviewed before exactly that plan is applied.
use super::AgentsPage;
use crate::forms::{self, Form, Saving};
use crate::gateway::Gateway;
use crate::ui::{self, Tone};
use a206_core::Command;
use a206_core::migration::{MigrationPlan, OldFileKind};
use gpui_kit::prelude::*;
use gpui_kit::{Context, Div, Entity, FontWeight, SharedString, WeakEntity, Window, div, px};

/// Open the plan the page read last.
pub fn review(page: &AgentsPage, window: &mut Window, cx: &mut Context<AgentsPage>) {
    let Some(plan) = page.plan.value.clone() else {
        return;
    };
    if plan.is_empty() && plan.old_files.is_empty() {
        return;
    }
    let heading = if plan.is_empty() {
        "Remove old files"
    } else {
        "Turn into agents"
    };
    let (gateway, owner) = (page.shell.gateway.clone(), cx.entity().downgrade());
    let form = cx.new(|_| Review {
        gateway,
        page: owner,
        plan,
        saving: Saving::default(),
    });
    forms::open(heading, 620., form, window, cx);
}

struct Review {
    gateway: Entity<Gateway>,
    page: WeakEntity<AgentsPage>,
    /// The plan confirmed is the one shown: one changed since is refused.
    plan: MigrationPlan,
    saving: Saving,
}

impl Form for Review {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let digest = self.plan.digest.clone();
        let (doing, command) = if self.plan.is_empty() {
            ("Removing old files", Command::ConfirmMigration { digest })
        } else {
            ("Turning into agents", Command::ApplyMigration { digest })
        };
        let gateway = self.gateway.clone();
        forms::save(self, &gateway, doing, command, window, cx, |form, _, cx| {
            form.page.update(cx, |page, cx| page.reread(cx)).ok();
        });
    }
}

fn part(title: &'static str, rows: impl IntoIterator<Item = Div>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1p5()
        .text_sm()
        .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
        .children(rows)
}

impl Render for Review {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let plan = &self.plan;
        let removing = plan.is_empty();
        let mut body = div().flex().flex_col().gap_4();
        if !plan.agents.is_empty() {
            let rows = plan.agents.iter().map(|planned| {
                div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(SharedString::from(planned.draft.name.clone()))
                            .child(ui::small(planned.words(), cx)),
                    )
                    .child(ui::chip(planned.draft.function.label(), Tone::Accent, cx))
            });
            body = body.child(part("New agents", rows));
        }
        if !plan.staffing.is_empty() {
            body = body.child(ui::muted(plan.staffing_words(), cx));
        }
        if !plan.notes.is_empty() {
            let rows = plan
                .notes
                .iter()
                .map(|note| ui::muted(note.to_string(), cx));
            body = body.child(part("Left as they are", rows));
        }
        if !plan.old_files.is_empty() {
            let rows = plan.old_files.iter().map(|file| {
                let kind = match file.kind {
                    OldFileKind::Profile => "a profile that is an agent now",
                    OldFileKind::Team => "a team that is its coordinator’s agent now",
                };
                div().child(format!("{}: {kind}", file.id))
            });
            body = body.child(part("Old files", rows));
            if removing {
                let words = "Only files unchanged since they became agents are removed.";
                body = body.child(ui::muted(words, cx));
            }
        }
        let verb = if removing {
            "Remove old files"
        } else {
            "Turn into agents"
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .id("migration-plan")
                    .max_h(px(480.))
                    .overflow_y_scroll()
                    .child(body),
            )
            .child(forms::footer(self, verb, cx))
    }
}
