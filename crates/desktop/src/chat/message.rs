//! One message of a transcript: the user's words, the agent's reply with
//! its reasoning and tool calls, or a note from the gateway.
use crate::ui::{self, Colors, Pressable as _, Shades as _, Tone};
use a206_core::{Message, Role, ToolCall, ToolCallState};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, Icon, IconSize};
use gpui_kit::component::text::TextView;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ClickEvent, ClipboardItem, FontWeight, SharedString, Window, div, px,
};
use std::collections::HashSet;
use std::rc::Rc;

/// Most characters of a tool's arguments or output a transcript lays out.
const SHOWN: usize = 8_000;

/// Which parts of a transcript the user expanded.
#[derive(Default)]
pub struct Expanded {
    pub reasoning: HashSet<a206_core::Id>,
    pub tools: HashSet<String>,
}

/// What a button in a message does.
pub type Act = Rc<dyn Fn(Part, &mut Window, &mut App)>;

#[derive(Debug, Clone)]
pub enum Part {
    /// Show or hide a message's reasoning.
    Reasoning(a206_core::Id),
    /// Show or hide a tool call.
    Tool(String),
    /// Copy the conversation up to a message into a new one.
    Fork(a206_core::Id),
}

pub fn render(message: &Message, expanded: &Expanded, act: Act, cx: &App) -> AnyElement {
    let c = Colors::of(cx);
    match message.role {
        Role::User => div()
            .group(GROUP)
            .w_full()
            .flex()
            .flex_col()
            .items_end()
            .gap_1()
            .px_6()
            .py_2()
            .child(
                div()
                    .max_w(px(640.))
                    .px_4()
                    .py_2()
                    .rounded_lg()
                    .bg(c.accent_subtle)
                    .text_color(c.text)
                    .child(TextView::markdown(
                        SharedString::from(format!("m-{}", message.id)),
                        message.text.clone(),
                    ))
                    .children(
                        message
                            .attachments
                            .iter()
                            .map(|a| attachment_chip(&a.name, cx).into_any_element()),
                    ),
            )
            .child(tools(message, ui::ago(message.at), act, cx))
            .into_any_element(),
        Role::Assistant => {
            let mut column = div()
                .group(GROUP)
                .debug_selector(|| GROUP.to_owned())
                .w_full()
                .flex()
                .flex_col()
                .gap_2()
                .px_6()
                .py_2();
            if !message.reasoning.is_empty() {
                column = column.child(reasoning(message, expanded, act.clone(), cx));
            }
            if !message.text.is_empty() {
                column = column.child(
                    div().text_color(c.text).child(
                        TextView::markdown(
                            SharedString::from(format!("m-{}", message.id)),
                            message.text.clone(),
                        )
                        .selectable(true),
                    ),
                );
            }
            for call in &message.tool_calls {
                column = column.child(tool_call(call, expanded, act.clone(), cx));
            }
            let timing = message.timing.as_ref().and_then(timing_words);
            // A reply that only called tools has nothing to copy or time.
            if timing.is_some() || !message.text.is_empty() {
                column = column.child(tools(message, timing.unwrap_or_default(), act, cx));
            } else {
                column = column.relative().child(corner(message, act, cx));
            }
            column.into_any_element()
        }
        Role::System | Role::Tool => div()
            .group(GROUP)
            .debug_selector(|| GROUP.to_owned())
            .relative()
            .w_full()
            .px_6()
            .py_1()
            .text_xs()
            .text_color(c.muted)
            .child(
                div()
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .bg(c.subtle)
                    .child(message.text.clone()),
            )
            .child(corner(message, act, cx))
            .into_any_element(),
    }
}

/// What a message's buttons show under: the pointer over any part of it.
const GROUP: &str = "message";

/// `words` under a message, and what can be done with it once the pointer is
/// over it.
fn tools(message: &Message, words: String, act: Act, cx: &App) -> impl IntoElement + use<> {
    let c = Colors::of(cx);
    let (id, text) = (message.id, message.text.clone());
    div()
        .flex()
        .items_center()
        .debug_selector(|| "under a message".to_owned())
        // The user's words are on the right, so theirs start from there.
        .when(message.role == Role::User, |row| row.flex_row_reverse())
        .gap_2()
        .h(px(24.))
        .text_xs()
        .text_color(c.subtle_text)
        .child(words)
        .child(
            div()
                .flex()
                .gap_1()
                .invisible()
                .group_hover(GROUP, |tools| tools.visible())
                .child(ui::button(
                    id,
                    "Copy",
                    ButtonVariant::Ghost,
                    !text.is_empty(),
                    move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                    },
                ))
                .child(ui::button(
                    id,
                    "Fork from here",
                    ButtonVariant::Ghost,
                    true,
                    move |_, window, cx| act(Part::Fork(id), window, cx),
                )),
        )
}

/// What can be done with a message that has no line of its own for it, over
/// its corner while the pointer is on it.
fn corner(message: &Message, act: Act, cx: &App) -> impl IntoElement + use<> {
    let c = Colors::of(cx);
    let id = message.id;
    div()
        .absolute()
        .top_0()
        .right_6()
        .rounded_md()
        .border_1()
        .border_color(c.border)
        .bg(c.surface)
        .invisible()
        .group_hover(GROUP, |corner| corner.visible())
        .child(ui::button(
            id,
            "Fork from here",
            ButtonVariant::Ghost,
            true,
            move |_, window, cx| act(Part::Fork(id), window, cx),
        ))
}

fn attachment_chip(name: &str, cx: &App) -> impl IntoElement {
    let c = Colors::of(cx);
    div()
        .mt_1()
        .flex()
        .items_center()
        .gap_1()
        .text_xs()
        .text_color(c.muted)
        .child(
            Icon::new(
                SharedString::from(format!("attach-{name}")),
                IconName::Attach,
            )
            .size(IconSize::Sm)
            .decorative(),
        )
        .child(name.to_owned())
}

fn reasoning(message: &Message, expanded: &Expanded, act: Act, cx: &App) -> AnyElement {
    let c = Colors::of(cx);
    let open = expanded.reasoning.contains(&message.id);
    let id = message.id;
    div()
        .flex()
        .flex_col()
        .rounded_md()
        .border_1()
        .border_color(c.border_subtle)
        .child(
            div()
                .id(SharedString::from(format!("reasoning-{id}")))
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .h(px(28.))
                .pressable(cx)
                .text_xs()
                .text_color(c.muted)
                .hover(|row| row.bg(c.hover))
                .child(
                    Icon::new(
                        SharedString::from(format!("reasoning-icon-{id}")),
                        if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronEnd
                        },
                    )
                    .size(IconSize::Sm)
                    .decorative(),
                )
                .child("Thinking")
                .on_click(move |_: &ClickEvent, window, cx| act(Part::Reasoning(id), window, cx)),
        )
        .when(open, |card| {
            card.child(
                div()
                    .px_3()
                    .pb_2()
                    .text_sm()
                    .text_color(c.muted)
                    .child(message.reasoning.clone()),
            )
        })
        .into_any_element()
}

/// A tool call's state as words and a tone.
pub fn call_state(state: &ToolCallState) -> (&'static str, Tone) {
    match state {
        ToolCallState::Requested => ("Requested", Tone::Neutral),
        ToolCallState::AwaitingApproval => ("Needs approval", Tone::Warning),
        ToolCallState::Running => ("Running", Tone::Info),
        ToolCallState::Succeeded => ("Done", Tone::Success),
        ToolCallState::Failed => ("Failed", Tone::Danger),
        ToolCallState::Denied => ("Denied", Tone::Danger),
        ToolCallState::Cancelled => ("Cancelled", Tone::Neutral),
        ToolCallState::Skipped => ("Skipped", Tone::Neutral),
    }
}

fn tool_call(call: &ToolCall, expanded: &Expanded, act: Act, cx: &App) -> AnyElement {
    let c = Colors::of(cx);
    let open = expanded.tools.contains(&call.id);
    let (state, tone) = call_state(&call.state);
    let key = call.id.clone();
    let summary = summary_of(&call.arguments);
    div()
        .flex()
        .flex_col()
        .rounded_md()
        .border_1()
        .border_color(c.border_subtle)
        .bg(c.surface)
        .child(
            div()
                .id(SharedString::from(format!("tool-{}", call.id)))
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .h(px(32.))
                .pressable(cx)
                .text_sm()
                .hover(|row| row.bg(c.hover))
                .child(
                    Icon::new(
                        SharedString::from(format!("tool-icon-{}", call.id)),
                        IconName::Terminal,
                    )
                    .size(IconSize::Sm)
                    .color(tone.text(&c))
                    .decorative(),
                )
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .child(call.tool.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(c.muted)
                        .font_family(ui::mono(cx))
                        .text_xs()
                        .child(summary),
                )
                .child(crate::ui::status_pill(state, tone, cx))
                .on_click(move |_: &ClickEvent, window, cx| {
                    act(Part::Tool(key.clone()), window, cx)
                }),
        )
        .when(open, |card| {
            card.child(code_block("Arguments", pretty(&call.arguments), cx))
                .when_some(call.output.clone(), |card, output| {
                    card.child(code_block("Output", output, cx))
                })
                .when_some(call.error.clone(), |card, error| {
                    card.child(
                        div()
                            .px_3()
                            .pb_2()
                            .text_sm()
                            .text_color(c.danger_text)
                            .child(error.to_string()),
                    )
                })
        })
        .into_any_element()
}

fn code_block(label: &'static str, text: String, cx: &App) -> impl IntoElement {
    let c = Colors::of(cx);
    let (shown, cut) = match text.char_indices().nth(SHOWN) {
        Some((end, _)) => (text[..end].to_owned(), true),
        None => (text, false),
    };
    div()
        .px_3()
        .pb_2()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_xs().text_color(c.muted).child(label))
        .child(
            div()
                .p_2()
                .rounded_md()
                .bg(c.sunken)
                .text_xs()
                .font_family(ui::mono(cx))
                .child(shown),
        )
        .when(cut, |block| {
            block.child(
                div()
                    .text_xs()
                    .text_color(c.muted)
                    .child(format!("Only the first {SHOWN} characters are shown.")),
            )
        })
}

/// The first argument value, as a one-line summary of a call.
fn summary_of(arguments: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(arguments) {
        Ok(serde_json::Value::Object(map)) => map
            .values()
            .find_map(|value| match value {
                serde_json::Value::String(text) => {
                    Some(text.lines().next().unwrap_or("").to_owned())
                }
                _ => None,
            })
            .unwrap_or_default(),
        _ => arguments.chars().take(120).collect(),
    }
}

fn pretty(arguments: &str) -> String {
    serde_json::from_str::<serde_json::Value>(arguments)
        .ok()
        .and_then(|value| serde_json::to_string_pretty(&value).ok())
        .unwrap_or_else(|| arguments.to_owned())
}

/// "Ran for 12 s · 45 tokens/s", when the gateway timed the reply.
pub fn timing_words(timing: &a206_core::Timing) -> Option<String> {
    let finished = timing.finished?;
    let millis = finished.saturating_sub(timing.started);
    if millis < 100 {
        // A reply that only called a tool: nothing worth timing.
        return None;
    }
    let seconds = millis as f64 / 1000.0;
    let mut words = format!("Ran for {}", duration(seconds));
    if let (Some(tokens), Some(first)) = (timing.output_tokens, timing.first_output) {
        let streaming = finished.saturating_sub(first) as f64 / 1000.0;
        if streaming > 0.0 {
            words.push_str(&format!(" · {:.0} tokens/s", tokens as f64 / streaming));
        }
    }
    Some(words)
}

fn duration(seconds: f64) -> String {
    if seconds < 60.0 {
        format!("{seconds:.1} s")
    } else {
        format!("{} min {:.0} s", (seconds / 60.0).floor(), seconds % 60.0)
    }
}
