//! The fields for what one run may use: model calls, tool calls and tokens.
use crate::forms;
use a206_core::ToolBudget;
use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Div, Entity, Window, div};

/// What a form needs while [`Limits::read`] finds none.
pub const NEEDED: &str = "limits that are whole numbers";

pub struct Limits {
    calls: Entity<InputState>,
    tools: Entity<InputState>,
    tokens: Entity<InputState>,
}

/// A limit as text to edit; none is no text.
pub fn written(limit: Option<u64>) -> String {
    limit.map(|limit| limit.to_string()).unwrap_or_default()
}

impl Limits {
    pub fn new<V: 'static>(budget: ToolBudget, window: &mut Window, cx: &mut Context<V>) -> Self {
        Self {
            calls: forms::line(budget.rounds.to_string(), "", window, cx),
            tools: forms::line(budget.tool_calls.to_string(), "", window, cx),
            tokens: forms::line(written(budget.tokens), "No limit", window, cx),
        }
    }

    pub fn read(&self, cx: &App) -> Option<ToolBudget> {
        let line = |field| forms::written(field, cx);
        ToolBudget::read(&line(&self.calls), &line(&self.tools), &line(&self.tokens))
    }

    /// The fields, side by side.
    pub fn row(&self, cx: &App) -> Div {
        let field = |label, state| forms::line_field(label, None, state, cx).flex_1().min_w_0();
        div()
            .flex()
            .gap_3()
            .child(field("Model calls a run", &self.calls))
            .child(field("Tool calls a run", &self.tools))
            .child(field("Tokens a run", &self.tokens))
    }

    /// What the fields take.
    pub fn hint(cx: &App) -> Div {
        crate::ui::small(
            format!(
                "Up to {} calls of each kind. A run that reaches a limit stops and says so.",
                ToolBudget::MAX
            ),
            cx,
        )
    }
}
