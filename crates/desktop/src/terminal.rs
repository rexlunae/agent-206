//! What the app cannot do itself, and the `agent206` command that does it.
use crate::ui;
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{App, ClipboardItem, Context, Entity, SharedString, Window, div};
use std::path::Path;

/// The `agent206` command that does `action` for the gateway whose data is in
/// `data_dir`.
pub fn command(data_dir: Option<&Path>, action: &str) -> String {
    match data_dir {
        Some(dir) => {
            let dir = quoted(&dir.display().to_string());
            format!("agent206 --data-dir {dir} {action}")
        }
        None => format!("agent206 {action}"),
    }
}

/// `argument` as a shell reads it: one word, whatever is in it.
pub fn quoted(argument: &str) -> String {
    format!("'{}'", argument.replace('\'', r"'\''"))
}

/// A selectable, copyable monospace read-only text field for a terminal command.
pub fn command_field(command: String, window: &mut Window, cx: &mut App) -> Entity<TextareaState> {
    cx.new(|cx| {
        TextareaState::new(window, cx)
            .auto_grow(2, 4)
            .default_value(command)
    })
}

/// Render a selectable, copyable monospace read-only command box.
pub fn command_box(field: &Entity<TextareaState>, cx: &App) -> impl IntoElement {
    ui::sends_on_enter().child(ui::filled(
        "Command",
        Textarea::new(field)
            .readonly(true)
            .aria_label("Command")
            .font_family(ui::mono(cx)),
    ))
}

/// Show `command` to run on the gateway's computer. `then` says what it does.
pub fn show(
    title: impl Into<SharedString>,
    command: String,
    then: &'static str,
    window: &mut Window,
    cx: &mut App,
) {
    let title = title.into();
    let field = command_field(command.clone(), window, cx);
    let view = cx.new(|_| Run {
        command,
        field,
        then,
        copied: false,
    });
    ui::show(move |_| title.clone(), 520., view, window, cx);
}

struct Run {
    command: String,
    field: Entity<TextareaState>,
    then: &'static str,
    copied: bool,
}

impl Render for Run {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label = if self.copied { "Copied" } else { "Copy" };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().text_sm().child(format!(
                "Run this in a terminal on the gateway’s computer. {}",
                self.then
            )))
            .child(command_box(&self.field, cx))
            .child(div().flex().justify_end().child(ui::button(
                "command",
                label,
                ButtonVariant::Primary,
                true,
                cx.listener(|run, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(run.command.clone()));
                    run.copied = true;
                    cx.notify();
                }),
            )))
    }
}
