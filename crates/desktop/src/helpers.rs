//! A conversation's helpers, in its details: which conversations were started
//! from it, and which models they may use.
pub mod start;

use crate::chat::composer::model_label;
use crate::chat::helper_card::badge_for;
use crate::models::{self, Models};
use crate::pages::Shell;
use crate::places::Place;
use crate::ui::{self, Colors, Pressable as _, Tone};
use a206_core::helpers::{self, Helper};
use a206_core::{Capability, Command, Id, ModelKey, Thread};
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::{IconName as KitIcon, Sizable as _, WindowExt as _};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, ClickEvent, Context, Div, SharedString, Window, div, px};

/// Whether the user may start helpers of `thread`: an agent whose own
/// capabilities turn helpers off starts none (RUN-058).
pub fn may_start(thread: &Thread) -> bool {
    thread.agent.is_none() || thread.grant.capabilities.contains(&Capability::SpawnAgent)
}

pub struct Helpers {
    shell: Shell,
    of: Id,
    more: Models<Option<ModelKey>>,
}

impl Helpers {
    pub fn new(shell: Shell, of: Id, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let snapshot = shell.gateway.read(cx).snapshot.clone();
        let more = models::adder(
            &snapshot,
            "Add a model",
            window,
            cx,
            |this: &mut Self, model, cx| this.allow(model, true, cx),
        );
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        Self { shell, of, more }
    }

    fn allow(&self, model: ModelKey, allowed: bool, cx: &mut App) {
        let command = Command::SetSubagentModel {
            id: self.of,
            model,
            allowed,
        };
        self.shell
            .send("Changing the models helpers may use", command, cx);
    }

    /// The models helpers may use, each with a way to take it out.
    fn models(&self, thread: &Thread, ready: bool, cx: &mut Context<Self>) -> Div {
        let snapshot = &self.shell.gateway.read(cx).snapshot;
        let named: Vec<(ModelKey, String)> = thread
            .subagent_models
            .iter()
            .map(|key| (key.clone(), model_label(key, snapshot)))
            .collect();
        let mut chips = div().flex().flex_wrap().items_center().gap_1p5();
        for (key, name) in named {
            let label = format!("Remove {name}");
            let gone = KitButton::new(SharedString::from(label.clone()))
                .ghost()
                .xsmall()
                .icon(KitIcon::Close)
                .accessibility_label(label.clone())
                .on_click(cx.listener(move |this, _, _, cx| this.allow(key.clone(), false, cx)));
            chips = chips.child(
                div()
                    .flex()
                    .items_center()
                    .child(ui::chip(name, Tone::Info, cx))
                    .children(ready.then(|| ui::marked(label, gone))),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .w_full()
            .child(chips)
            .child(models::field("Models helpers may use", &self.more))
    }

    /// A row for `helper` and each below it, `deep` levels in.
    fn rows(&self, helper: &Helper, deep: u8, into: &mut Vec<AnyElement>, cx: &App) {
        let c = Colors::of(cx);
        let (id, shell) = (helper.id, self.shell.clone());
        let snapshot = &self.shell.gateway.read(cx).snapshot;
        let state = snapshot.thread(id).map(badge_for);
        let named_as = format!("helper:{}", helper.title);
        let works_as = helper.works_as.as_ref().map(|name| format!("As {name}"));
        let title = div()
            .flex()
            .items_center()
            .gap_2()
            .child(ui::clipped(helper.title.clone()))
            .child(ui::chip(helper.mode.label(), Tone::Accent, cx))
            .children(works_as.map(|name| ui::chip(name, Tone::Neutral, cx)))
            .children(state.map(|(tone, label)| ui::chip(label, tone, cx)))
            .children(
                helper
                    .more
                    .then(|| ui::small("Has more helpers", cx).flex_none()),
            );
        let given = helper.given.lines().into_iter();
        let given: Vec<_> = given.map(|line| ui::small(line, cx)).collect();
        into.push(
            div()
                .id(SharedString::from(format!("helper-{id}")))
                .debug_selector(move || named_as)
                .ml(px(16. * f32::from(deep)))
                .px_2()
                .py_1()
                .rounded_md()
                .pressable(cx)
                .hover(|row| row.bg(c.hover))
                .child(title)
                .children(given)
                .on_click(move |_: &ClickEvent, window, cx| {
                    window.close_all_dialogs(cx);
                    shell.go(Place::Chat(Some(id)), window, cx);
                })
                .into_any_element(),
        );
        for below in &helper.below {
            self.rows(below, deep.saturating_add(1), into, cx);
        }
    }
}

impl Render for Helpers {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let gateway = self.shell.gateway.read(cx);
        let (snapshot, ready) = (gateway.snapshot.clone(), gateway.ready());
        let Some(thread) = snapshot.thread(self.of) else {
            return div();
        };
        let from = thread.parent.map(|parent| {
            let Some(parent) = snapshot.thread(parent) else {
                return ui::field_row("Started from", "A conversation that was deleted", cx);
            };
            let (shell, id) = (self.shell.clone(), parent.id);
            let link = ui::button(
                "helper-from",
                parent.title.clone(),
                ButtonVariant::Ghost,
                true,
                move |_, window, cx| {
                    window.close_all_dialogs(cx);
                    shell.go(Place::Chat(Some(id)), window, cx);
                },
            );
            ui::field_row("Started from", link, cx)
        });
        let mut rows = Vec::new();
        for helper in helpers::tree(&snapshot, self.of) {
            self.rows(&helper, 0, &mut rows, cx);
        }
        let start = may_start(thread).then(|| {
            let (shell, of) = (self.shell.clone(), self.of);
            let label = "Start a helper…";
            let open = move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                start::open(&shell, of, window, cx);
            };
            div().flex().child(ui::button(
                "helper",
                label,
                ButtonVariant::Secondary,
                ready,
                open,
            ))
        });
        div()
            .flex()
            .flex_col()
            .gap_2()
            .children(from)
            .children(rows)
            .child(
                ui::field_row("Models helpers may use", self.models(thread, ready, cx), cx)
                    .items_start(),
            )
            .children(start)
    }
}
