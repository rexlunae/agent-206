//! One message of a transcript: author header, compaction badge, reasoning
//! (with live state and Markdown), message body, images and attachments,
//! rich tool traces (with duration, inline diffs, search sources, helper
//! cards, redaction/injection notes, and nested graph steps), and timing.
use super::helper_card::{self, HelperCard};
use super::timing;
use crate::ui::{self, Colors, Pressable as _, Shades as _, Tone};
use a206_core::words::{bytes, hook_note};
use a206_core::{
    CompactionTrigger, Id, Message, OutputCount, OutputReduction, Role, Snapshot, ToolCall,
    ToolCallState,
};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, Icon, IconSize};
use gpui_kit::component::text::TextView;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ClickEvent, ClipboardItem, Div, Entity, FontWeight, SharedString, Window, div,
    px,
};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// Most characters of a tool's arguments or output a transcript lays out.
const SHOWN: usize = 8_000;
const DIFF_MAX_LINES: usize = 60;

const WEB_SEARCH: &str = "ext__agent206_web__web_search";
const EDIT_FILE: &str = "ext__agent206_workspace__edit_text_file";
const APPLY_PATCH: &str = "ext__agent206_workspace__apply_patch";

/// Which parts of a transcript the user expanded.
#[derive(Default)]
pub struct Expanded {
    pub reasoning: HashSet<Id>,
    pub tools: HashSet<String>,
    pub graphs: HashSet<String>,
}

/// What a button in a message does.
pub type Act = Rc<dyn Fn(Part, &mut Window, &mut App)>;

#[derive(Debug, Clone)]
pub enum Part {
    /// Show or hide a message's reasoning.
    Reasoning(Id),
    /// Show or hide a tool call.
    Tool(String),
    /// Show or hide a graph call's nested steps.
    GraphSteps(String),
    /// Copy the conversation up to a message into a new one.
    Fork(Id),
    /// Open a canonical app place suggested by `app_open` or `app_request`.
    OpenPlace(a206_core::app::Place, Option<String>),
}

/// Extra context about how `message` sits in its conversation.
pub struct Context<'a> {
    pub snapshot: &'a Snapshot,
    pub helpers: &'a HashMap<Id, Entity<HelperCard>>,
    pub live_reasoning: bool,
    pub ran_ms: Option<u64>,
}

pub fn render(
    message: &Message,
    expanded: &Expanded,
    ctx: &Context<'_>,
    act: Act,
    cx: &App,
) -> AnyElement {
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
                            .images
                            .iter()
                            .map(|img| image_chip(&img.name, img.size, cx).into_any_element()),
                    )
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
            let author = message.backend.label();
            let mut column = div()
                .group(GROUP)
                .debug_selector(|| GROUP.to_owned())
                .w_full()
                .flex()
                .flex_col()
                .gap_2()
                .px_6()
                .py_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c.text)
                                .child(author),
                        )
                        .when(message.at > 0, |row| {
                            row.child(div().text_color(c.subtle_text).child(ui::ago(message.at)))
                        }),
                );
            if !message.reasoning.is_empty() {
                column = column.child(reasoning(
                    message,
                    expanded,
                    ctx.live_reasoning,
                    act.clone(),
                    cx,
                ));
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
                column = column.child(tool_call(
                    call,
                    expanded,
                    ctx.snapshot,
                    ctx.helpers,
                    act.clone(),
                    cx,
                ));
            }
            let footer_note = timing_footer(message, ctx.ran_ms);
            if footer_note.is_some() || !message.text.is_empty() {
                column = column.child(tools(message, footer_note.unwrap_or_default(), act, cx));
            } else {
                column = column.relative().child(corner(message, act, cx));
            }
            column.into_any_element()
        }
        Role::System | Role::Tool => {
            let compaction_badge = message.compaction.as_ref().map(|compaction| {
                let verb = match compaction.trigger {
                    CompactionTrigger::Automatic => "Automatically summarized",
                    CompactionTrigger::Manual => "Summarized",
                };
                let n = compaction.messages as usize;
                let messages = ui::count(n, "earlier message", "earlier messages");
                ui::chip(format!("{verb} {messages}"), Tone::Accent, cx)
            });
            div()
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
                        .py_2()
                        .rounded_md()
                        .bg(c.subtle)
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .children(compaction_badge)
                        .child(TextView::markdown(
                            SharedString::from(format!("sys-{}", message.id)),
                            message.text.clone(),
                        )),
                )
                .child(corner(message, act, cx))
                .into_any_element()
        }
    }
}

/// Build the timing footer line combining response time/speed and full turn duration.
fn timing_footer(message: &Message, ran_ms: Option<u64>) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(note) = message.timing.as_ref().and_then(timing::reply_note) {
        parts.push(note);
    }
    if let Some(ran) = ran_ms {
        let label = format!("Ran for {}", timing::duration(ran));
        if !parts.iter().any(|p| p.contains(&timing::duration(ran))) {
            parts.push(label);
        }
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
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

fn image_chip(name: &str, size: u64, cx: &App) -> impl IntoElement {
    let c = Colors::of(cx);
    div()
        .mt_1()
        .flex()
        .items_center()
        .gap_1()
        .text_xs()
        .text_color(c.muted)
        .child(
            Icon::new(SharedString::from(format!("image-{name}")), IconName::File)
                .size(IconSize::Sm)
                .decorative(),
        )
        .child(format!("{name} · {}", bytes(size)))
}

fn reasoning(message: &Message, expanded: &Expanded, live: bool, act: Act, cx: &App) -> AnyElement {
    let c = Colors::of(cx);
    let open = expanded.reasoning.contains(&message.id);
    let id = message.id;
    let label = if live { "Thinking…" } else { "Thinking" };
    div()
        .flex()
        .flex_col()
        .rounded_md()
        .border_1()
        .border_color(if live { c.info } else { c.border_subtle })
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
                .text_color(if live { c.info_text } else { c.muted })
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
                .child(label)
                .when(message.reasoning_shortened, |row| {
                    row.child(ui::chip("Shortened", Tone::Warning, cx))
                })
                .on_click(move |_: &ClickEvent, window, cx| act(Part::Reasoning(id), window, cx)),
        )
        .when(open, |card| {
            card.child(
                div()
                    .px_3()
                    .pb_2()
                    .text_sm()
                    .text_color(c.muted)
                    .child(TextView::markdown(
                        SharedString::from(format!("reasoning-md-{id}")),
                        message.reasoning.clone(),
                    )),
            )
            .when(message.reasoning_shortened, |card| {
                card.child(div().px_3().pb_2().child(ui::chip(
                    "Reasoning was longer than a message keeps; the rest was not recorded.",
                    Tone::Warning,
                    cx,
                )))
            })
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

fn tool_call(
    call: &ToolCall,
    expanded: &Expanded,
    snapshot: &Snapshot,
    helpers: &HashMap<Id, Entity<HelperCard>>,
    act: Act,
    cx: &App,
) -> AnyElement {
    let c = Colors::of(cx);
    let open = expanded.tools.contains(&call.id);
    let (state, tone) = call_state(&call.state);
    let key = call.id.clone();
    let summary = summary_of(&call.arguments);
    let call_duration = call
        .timing
        .as_ref()
        .and_then(a206_core::Timing::duration)
        .map(timing::duration);

    let rich = rich_tool_view(call, snapshot, helpers, act.clone(), cx);
    let notices = tool_notices(call, cx);

    let graph_steps = (!call.steps.is_empty()).then(|| {
        let done = call
            .steps
            .iter()
            .filter(|s| s.state == ToolCallState::Succeeded)
            .count();
        let active = call.steps.iter().any(|s| !s.state.is_final());
        let steps_open = active || expanded.graphs.contains(&call.id);
        let noun = if call.steps.len() == 1 {
            "step"
        } else {
            "steps"
        };
        let graph_key = call.id.clone();
        let act_steps = act.clone();
        let mut box_div = div()
            .mx_3()
            .mb_2()
            .rounded_md()
            .border_1()
            .border_color(c.border_subtle)
            .flex()
            .flex_col()
            .child(
                div()
                    .id(SharedString::from(format!("graph-steps-{}", call.id)))
                    .px_2()
                    .py_1()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .text_xs()
                    .text_color(c.muted)
                    .pressable(cx)
                    .hover(|r| r.bg(c.hover))
                    .child(
                        Icon::new(
                            SharedString::from(format!("graph-icon-{}", call.id)),
                            if steps_open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronEnd
                            },
                        )
                        .size(IconSize::Sm)
                        .decorative(),
                    )
                    .child(format!(
                        "Graph {noun}: {} run, {done} succeeded",
                        call.steps.len()
                    ))
                    .on_click(move |_: &ClickEvent, window, cx| {
                        act_steps(Part::GraphSteps(graph_key.clone()), window, cx);
                    }),
            );
        if steps_open {
            let mut inner = div().px_2().pb_2().flex().flex_col().gap_1p5();
            for step in &call.steps {
                inner = inner.child(tool_call(
                    step,
                    expanded,
                    snapshot,
                    helpers,
                    act.clone(),
                    cx,
                ));
            }
            box_div = box_div.child(inner);
        }
        box_div
    });

    let args_label = if call.healed {
        "Arguments (repaired)"
    } else {
        "Arguments"
    };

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
                .children(call_duration.map(|d| ui::small(d, cx).flex_none()))
                .child(crate::ui::status_pill(state, tone, cx))
                .on_click(move |_: &ClickEvent, window, cx| {
                    act(Part::Tool(key.clone()), window, cx)
                }),
        )
        .children(rich)
        .children(notices)
        .children(graph_steps)
        .when(open, |card| {
            card.child(code_block(args_label, pretty(&call.arguments), cx))
                .when_some(call.output.clone(), |card, output| {
                    card.child(code_block("Output", output, cx))
                })
                .when_some(call.error.clone(), |card, error| {
                    card.child(
                        div()
                            .px_3()
                            .pb_2()
                            .child(ui::problem("Tool failed", &error, cx)),
                    )
                })
        })
        .into_any_element()
}

/// Rich inline visualization beside a tool's header: colorized diffs for edits
/// and patches, source lists for web searches, helper thread cards, and
/// `app_open`/`app_request` cards.
fn rich_tool_view(
    call: &ToolCall,
    snapshot: &Snapshot,
    helpers: &HashMap<Id, Entity<HelperCard>>,
    act: Act,
    cx: &App,
) -> Option<AnyElement> {
    if let Some(child_id) = helper_card::spawned_helper_id(call)
        && let Some(card) = helpers.get(&child_id)
    {
        return Some(card.clone().into_any_element());
    }
    if call.state == ToolCallState::Succeeded
        && matches!(
            call.tool.as_str(),
            a206_core::app::OPEN | a206_core::app::REQUEST
        )
    {
        return app_tool_card(call, snapshot, act, cx);
    }
    match a206_core::tools::current_tool_name(&call.tool) {
        EDIT_FILE => {
            let map = serde_json::from_str::<serde_json::Value>(&call.arguments).ok()?;
            let path = map.get("path")?.as_str()?;
            let before = map
                .get("old_text")
                .or_else(|| map.get("before"))?
                .as_str()?;
            let after = map.get("new_text").or_else(|| map.get("after"))?.as_str()?;
            Some(inline_diff(path, before, after, cx).into_any_element())
        }
        APPLY_PATCH => {
            let map = serde_json::from_str::<serde_json::Value>(&call.arguments).ok()?;
            let patch = map.get("patch")?.as_str()?;
            Some(inline_patch(patch, cx).into_any_element())
        }
        WEB_SEARCH if call.state == ToolCallState::Succeeded => {
            let output = call.output.as_deref()?;
            let items = parse_search_results(output)?;
            if items.is_empty() {
                return None;
            }
            let c = Colors::of(cx);
            let mut list = div().px_3().pb_2().flex().flex_col().gap_1();
            for (title, url, snippet) in items.into_iter().take(6) {
                list = list.child(
                    div()
                        .px_2p5()
                        .py_1p5()
                        .rounded_md()
                        .bg(c.subtle)
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(c.text)
                                .child(title),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(c.accent_text)
                                .truncate()
                                .child(url),
                        )
                        .when(!snippet.is_empty(), |card| {
                            card.child(div().text_xs().text_color(c.muted).child(snippet))
                        }),
                );
            }
            Some(list.into_any_element())
        }
        _ => None,
    }
}

/// Read-only transcript card for a succeeded `app_open` or `app_request` call
/// (APP-021, APP-030): attributes agent-authored `why`/proposed values clearly
/// and only navigates to the named place (never mutates settings here).
fn app_tool_card(call: &ToolCall, snapshot: &Snapshot, act: Act, cx: &App) -> Option<AnyElement> {
    use a206_core::app::{self, ChangeRequest, Opening, Place, Setting};
    let asking = call.tool == app::REQUEST;
    let (place_name, target_id, why, changes, details) = if asking {
        let req = serde_json::from_str::<ChangeRequest>(&call.arguments).ok()?;
        (req.place, req.id, req.why, req.changes, req.details)
    } else {
        let opening = serde_json::from_str::<Opening>(&call.arguments).ok()?;
        (opening.place, opening.id, opening.why, Vec::new(), None)
    };
    let place = Place::parse(&place_name)?;
    if !crate::pages::Shell::can_show(place, target_id.as_deref()) {
        return None;
    }
    let c = Colors::of(cx);
    let label = place.label();
    let heading = if asking {
        format!("The agent asks you to change {label}")
    } else {
        format!("The agent suggests opening {label}")
    };
    let proposed: Vec<(&'static str, String)> = changes
        .into_iter()
        .filter_map(|change| {
            let setting = Setting::parse(&change.setting).ok()?;
            let current = format_json_value(&setting.read(&snapshot.settings), false);
            let next = format_json_value(&change.value, false);
            Some((setting.label(), format!("Now {current}; proposed {next}")))
        })
        .collect();
    let open_label = format!("Open {label}");
    let open_id = format!("app-card-open-{}", call.id);
    let card = div()
        .px_3()
        .pb_2()
        .child(
            div()
                .p_3()
                .rounded_md()
                .border_1()
                .border_color(c.card_border)
                .bg(c.subtle)
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c.text)
                                .child(heading),
                        )
                        .when(asking && place.user_only(), |row| {
                            row.child(ui::chip("Only you can change this", Tone::Warning, cx))
                        }),
                )
                .child(div().text_xs().text_color(c.text).child(why))
                .children(
                    proposed
                        .into_iter()
                        .map(|(k, v)| ui::field_row(k, SharedString::from(v), cx)),
                )
                .when_some(details, |col, details| {
                    col.child(div().text_xs().text_color(c.text).child(details))
                })
                .when(asking, |col| {
                    col.child(
                        div()
                            .text_xs()
                            .text_color(c.muted)
                            .child("Nothing changes from this card. Review or apply this request on the page it opens or in the Inbox."),
                    )
                })
                .child(div().flex().justify_start().child(ui::button(
                    open_id,
                    open_label,
                    ButtonVariant::Secondary,
                    true,
                    move |_, window, cx| {
                        act(Part::OpenPlace(place, target_id.clone()), window, cx);
                    },
                ))),
        )
        .into_any_element();
    Some(card)
}

fn format_json_value(value: &serde_json::Value, whole: bool) -> String {
    const MAX_LEN: usize = 240;
    let text = match value {
        serde_json::Value::Null => "none".to_owned(),
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    match text.char_indices().nth(MAX_LEN).filter(|_| !whole) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text,
    }
}

/// Compact colorized line diff for `edit_text_file`.
fn inline_diff(path: &str, before: &str, after: &str, cx: &App) -> Div {
    let c = Colors::of(cx);
    let mut rows = div()
        .mx_3()
        .mb_2()
        .rounded_md()
        .border_1()
        .border_color(c.border_subtle)
        .bg(c.sunken)
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(
            div()
                .px_2p5()
                .py_1()
                .bg(c.subtle)
                .border_b_1()
                .border_color(c.border_subtle)
                .text_xs()
                .font_family(ui::mono(cx))
                .text_color(c.muted)
                .child(format!("Changes to {path}")),
        );
    let mut shown = 0usize;
    let total = before.lines().count() + after.lines().count();
    for line in before.lines() {
        if shown >= DIFF_MAX_LINES {
            break;
        }
        shown += 1;
        rows = rows.child(
            div()
                .px_2p5()
                .py_0p5()
                .bg(c.danger_subtle)
                .text_color(c.danger_text)
                .font_family(ui::mono(cx))
                .text_xs()
                .child(format!("- {line}")),
        );
    }
    for line in after.lines() {
        if shown >= DIFF_MAX_LINES {
            break;
        }
        shown += 1;
        rows = rows.child(
            div()
                .px_2p5()
                .py_0p5()
                .bg(c.success_subtle)
                .text_color(c.success_text)
                .font_family(ui::mono(cx))
                .text_xs()
                .child(format!("+ {line}")),
        );
    }
    if total > DIFF_MAX_LINES {
        rows = rows.child(
            div()
                .px_2p5()
                .py_1()
                .text_xs()
                .text_color(c.muted)
                .child(format!("… {} more lines", total - DIFF_MAX_LINES)),
        );
    }
    rows
}

/// Compact colorized view for unified `apply_patch` payloads.
fn inline_patch(patch: &str, cx: &App) -> Div {
    let c = Colors::of(cx);
    let mut rows = div()
        .mx_3()
        .mb_2()
        .rounded_md()
        .border_1()
        .border_color(c.border_subtle)
        .bg(c.sunken)
        .overflow_hidden()
        .flex()
        .flex_col();
    let lines: Vec<&str> = patch.lines().collect();
    for line in lines.iter().take(DIFF_MAX_LINES) {
        let (bg, fg) = if line.starts_with('+') && !line.starts_with("+++") {
            (c.success_subtle, c.success_text)
        } else if line.starts_with('-') && !line.starts_with("---") {
            (c.danger_subtle, c.danger_text)
        } else if line.starts_with("@@") || line.starts_with("***") {
            (c.subtle, c.accent_text)
        } else {
            (c.sunken, c.muted)
        };
        rows = rows.child(
            div()
                .px_2p5()
                .py_0p5()
                .bg(bg)
                .text_color(fg)
                .font_family(ui::mono(cx))
                .text_xs()
                .child((*line).to_owned()),
        );
    }
    if lines.len() > DIFF_MAX_LINES {
        rows = rows.child(
            div()
                .px_2p5()
                .py_1()
                .text_xs()
                .text_color(c.muted)
                .child(format!("… {} more lines", lines.len() - DIFF_MAX_LINES)),
        );
    }
    rows
}

fn parse_search_results(output: &str) -> Option<Vec<(String, String, String)>> {
    let val: serde_json::Value = serde_json::from_str(output).ok()?;
    let arr = val
        .get("results")
        .and_then(|v| v.as_array())
        .or_else(|| val.as_array())?;
    let mut out = Vec::new();
    for item in arr {
        let Some(url) = item.get("url").and_then(|v| v.as_str()) else {
            continue;
        };
        let title = item
            .get("title")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(url)
            .to_owned();
        let snippet = item
            .get("snippet")
            .or_else(|| item.get("description"))
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned();
        out.push((title, url.to_owned(), snippet));
    }
    Some(out)
}

/// What was done to the call and its result, and what was said of it.
fn tool_notes(call: &ToolCall) -> Vec<String> {
    let mut notes = Vec::new();
    if !call.redactions.is_empty() {
        notes.push(format!(
            "Credentials removed before the model saw this result: {}",
            format_counts(&call.redactions)
        ));
    }
    if !call.injection.is_empty() {
        notes.push(format!(
            "This result contains text addressed to the model, marked as tool data: {}",
            format_counts(&call.injection)
        ));
    }
    if let Some(count) = call.repeated {
        notes.push(format!(
            "Requested the same way {count} times in a row; the model was told."
        ));
    }
    if let Some(reduction) = &call.reduction {
        notes.push(reduction_note(reduction));
    }
    notes.extend(call.hook_notes.iter().map(hook_note));
    notes
}

fn tool_notices(call: &ToolCall, cx: &App) -> Option<Div> {
    let notes = tool_notes(call);
    if notes.is_empty() {
        return None;
    }
    let mut column = div().px_3().pb_2().flex().flex_col().gap_0p5();
    for note in notes {
        column = column.child(ui::small(note, cx));
    }
    Some(column)
}

fn format_counts(items: &[OutputCount]) -> String {
    items
        .iter()
        .map(|item| format!("{} × {}", item.name, item.count))
        .collect::<Vec<_>>()
        .join(", ")
}

fn reduction_note(reduction: &OutputReduction) -> String {
    let layer = if reduction.user_rule {
        "your"
    } else {
        "the built-in"
    };
    let counts: String = reduction
        .counts
        .iter()
        .map(|count| format!("; {}: {}", count.name, count.count))
        .collect();
    format!(
        "Shortened for the model by {layer} output rule `{}` from {} bytes{counts}",
        reduction.rule, reduction.original_bytes
    )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_says_what_an_extension_noted_on_it() {
        let said = Id::new_v4().to_string();
        let mut call: ToolCall = serde_json::from_value(serde_json::json!({
            "id": "call",
            "tool": "execute_command",
            "arguments": "{}",
            "digest": "",
            "state": "denied",
        }))
        .unwrap();
        assert_eq!(tool_notes(&call), [""; 0]);
        call.hook_notes = vec![a206_core::HookNote {
            extension: "lint".to_owned(),
            hook: "check".to_owned(),
            event: a206_core::extension::HookEvent::PreToolUse,
            message: said.clone(),
        }];
        assert_eq!(
            tool_notes(&call),
            [format!("Extension lint, check: {said}")]
        );
    }
}
