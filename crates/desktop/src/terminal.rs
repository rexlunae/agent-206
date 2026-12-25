//! What the app cannot do itself, and the `agent206` command that does it.
use crate::ui;
use future_css_gpui::components::ButtonVariant;
use gpui_kit::prelude::*;
use gpui_kit::{App, ClipboardItem, Context, SharedString, Window, div};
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

/// Show `command` to run on the gateway's computer. `then` says what it does.
pub fn show(
    title: impl Into<SharedString>,
    command: String,
    then: &'static str,
    window: &mut Window,
    cx: &mut App,
) {
    let title = title.into();
    let view = cx.new(|_| Run { command, then });
    ui::show(move |_| title.clone(), 520., view, window, cx);
}

struct Run {
    command: String,
    then: &'static str,
}

impl Render for Run {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let copied = self.command.clone();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().text_sm().child(format!(
                "Run this in a terminal on the gateway’s computer. {}",
                self.then
            )))
            .child(ui::code(self.command.clone(), cx))
            .child(div().flex().justify_end().child(ui::button(
                "command",
                "Copy",
                ButtonVariant::Primary,
                true,
                move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
                },
            )))
    }
}
