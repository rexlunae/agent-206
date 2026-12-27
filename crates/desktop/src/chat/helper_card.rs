//! Inline helper card in the parent conversation (GW-027, RUN-059):
//! title, live status badge (paused / waiting-on-user outranking running),
//! latest report and progress, expandable last 4 messages with inline
//! steer/send input, and Pause / Resume / Stop / Open conversation controls
//! strictly targeting the helper child thread.
use crate::pages::Shell;
use crate::places::Place;
use crate::ui::{self, Colors, Pressable as _, Tone};
use a206_core::{
    CodingBackend, Command, ErrorReport, HelperReport, Id, Role, RunState, Thread, ToolCall,
    ToolCallState,
};
use future_css_gpui::IconName;
use future_css_gpui::components::{Button, ButtonSize, ButtonVariant, Icon, IconSize};
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{App, ClickEvent, Context, Entity, FontWeight, SharedString, Window, div};
use std::rc::Rc;

const RECENT: usize = 4;
const CLIP: usize = 600;
const HELPER_SPAWN: &str = "helper_spawn";

/// Extract the spawned helper conversation ID from a succeeded `helper_spawn`
/// tool call.
pub fn spawned_helper_id(call: &ToolCall) -> Option<Id> {
    if a206_core::tools::current_tool_name(&call.tool) != HELPER_SPAWN
        || call.state != ToolCallState::Succeeded
    {
        return None;
    }
    let output = call.output.as_deref()?;
    serde_json::from_str::<serde_json::Value>(output)
        .ok()?
        .get("thread")?
        .as_str()?
        .parse()
        .ok()
}

/// Live status badge for a helper; pause and waiting-on-user outrank running.
pub fn badge_for(thread: &Thread) -> (Tone, &'static str) {
    match thread.state {
        RunState::Running if thread.paused || thread.held => (Tone::Warning, "Paused"),
        RunState::Running if a206_core::waiting::count(thread) > 0 => {
            (Tone::Warning, "Waiting on you")
        }
        _ => {
            let (_, tone, words) = super::conversation::state_of(thread);
            (tone, words)
        }
    }
}

/// Whether the helper's active run can be paused.
fn pausable(thread: &Thread) -> bool {
    thread.state == RunState::Running
        && !thread.paused
        && !thread.held
        && thread.backend == CodingBackend::Native
        && thread.compacting.is_none()
}

/// Whether a paused helper run can be resumed.
fn resumable(thread: &Thread) -> bool {
    thread.state == RunState::Running && thread.paused
}

/// Whether the helper accepts inline messages: `Some(true)` to steer an active
/// native run, `Some(false)` to send a follow-up to an inactive helper, `None`
/// while cancelling or unable to steer.
fn message_mode(thread: &Thread) -> Option<bool> {
    if thread.state == RunState::Running
        && thread.backend == CodingBackend::Native
        && thread.compacting.is_none()
    {
        Some(true)
    } else if !thread.state.is_active() {
        Some(false)
    } else {
        None
    }
}

fn clip(text: &str) -> String {
    if text.len() <= CLIP {
        return text.to_owned();
    }
    let mut end = CLIP;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// Last 4 non-empty user/assistant messages of a helper, oldest first.
pub fn recent_messages(thread: &Thread) -> Vec<(Role, String)> {
    let mut recent: Vec<(Role, String)> = thread
        .messages
        .iter()
        .rev()
        .filter(|m| matches!(m.role, Role::User | Role::Assistant) && !m.text.trim().is_empty())
        .take(RECENT)
        .map(|m| (m.role.clone(), clip(m.text.trim())))
        .collect();
    recent.reverse();
    recent
}

/// Latest report summary line with optional percentage progress.
pub fn report_line(report: &HelperReport) -> String {
    match report.progress {
        Some(progress) => format!("{} ({progress}%)", report.status),
        None => report.status.clone(),
    }
}

/// One helper card embedded in its parent conversation's transcript.
pub struct HelperCard {
    parent_id: Id,
    child_id: Id,
    shell: Shell,
    expanded: bool,
    steer_input: Entity<TextareaState>,
    sending: bool,
    failure: Option<ErrorReport>,
    on_layout: Rc<dyn Fn(&mut App)>,
}

impl HelperCard {
    pub fn new(
        parent_id: Id,
        child_id: Id,
        shell: Shell,
        on_layout: Rc<dyn Fn(&mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let steer_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 4)
                .submit_on_enter(true)
                .placeholder("Steer or message this helper")
        });
        cx.subscribe_in(
            &steer_input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { shift: false, .. } => this.submit(window, cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            },
        )
        .detach();
        cx.observe(&shell.gateway, |this, _, cx| {
            (this.on_layout)(cx);
            cx.notify();
        })
        .detach();
        Self {
            parent_id,
            child_id,
            shell,
            expanded: false,
            steer_input,
            sending: false,
            failure: None,
            on_layout,
        }
    }

    /// Look up `child_id` only if it is actually a child of `parent_id`, so a
    /// malformed or spoofed tool output can never target the parent or an
    /// unrelated conversation (GW-027).
    fn child_thread(&self, cx: &App) -> Option<Thread> {
        self.shell
            .gateway
            .read(cx)
            .snapshot
            .thread(self.child_id)
            .filter(|t| t.parent == Some(self.parent_id))
            .cloned()
    }

    fn toggle(&mut self, cx: &mut Context<Self>) {
        self.expanded = !self.expanded;
        (self.on_layout)(cx);
        cx.notify();
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sending {
            return;
        }
        let mode = if self.shell.gateway.read(cx).ready() {
            self.child_thread(cx).as_ref().and_then(message_mode)
        } else {
            None
        };
        let Some(steering) = mode else {
            return;
        };
        let typed = self.steer_input.read(cx).value().trim().to_owned();
        if typed.is_empty() {
            return;
        }
        let kept = self.steer_input.read(cx).value().to_owned();
        self.steer_input
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.sending = true;
        self.failure = None;
        let child_id = self.child_id;
        let command = if steering {
            Command::Steer {
                thread: child_id,
                text: typed,
            }
        } else {
            Command::Send {
                thread: child_id,
                text: typed,
                attachments: Vec::new(),
                images: Vec::new(),
            }
        };
        let doing = if steering {
            "Steering the helper"
        } else {
            "Sending a message to the helper"
        };
        let this = cx.entity().downgrade();
        let input = self.steer_input.clone();
        let handle = window.window_handle();
        let on_layout = self.on_layout.clone();
        self.shell.gateway.update(cx, |gateway, cx| {
            gateway.call(doing, command, cx, move |_, result, cx| {
                let err = result.err();
                this.update(cx, |card, cx| {
                    card.sending = false;
                    card.failure = err.clone();
                    cx.notify();
                })
                .ok();
                if err.is_some() {
                    handle
                        .update(cx, |_, window, cx| {
                            input.update(cx, |state, cx| {
                                if state.value().is_empty() {
                                    ui::write(state, kept.into(), window, cx);
                                }
                            });
                        })
                        .ok();
                }
                (on_layout)(cx);
            });
        });
        cx.notify();
    }
}

impl Render for HelperCard {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::of(cx);
        let ready = self.shell.gateway.read(cx).ready();
        let Some(child) = self.child_thread(cx) else {
            return div()
                .px_3()
                .pb_2()
                .child(
                    div()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .border_1()
                        .border_color(c.border_subtle)
                        .bg(c.subtle)
                        .text_xs()
                        .text_color(c.muted)
                        .child("This helper no longer exists."),
                )
                .into_any_element();
        };

        let child_id = self.child_id;
        let (tone, badge_label) = badge_for(&child);
        let running = child.state == RunState::Running;
        let can_pause = pausable(&child);
        let can_resume = resumable(&child);
        let mode = message_mode(&child);
        let recent = recent_messages(&child);
        let disclosure_label = if running {
            "Messages and steering"
        } else {
            "Messages"
        };
        let input_has_text = !self.steer_input.read(cx).value().trim().is_empty();
        let send_enabled = ready && !self.sending && mode.is_some() && input_has_text;
        let send_label = if mode == Some(true) { "Steer" } else { "Send" };
        let send_selector = if mode == Some(true) {
            "Steer helper"
        } else {
            "Send to helper"
        };

        let report_block = match &child.report {
            Some(report) => div()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .text_xs()
                        .text_color(c.text)
                        .child(format!("Latest report: {}", report_line(report))),
                )
                .when_some(report.detail.clone(), |col, detail| {
                    col.child(div().text_xs().text_color(c.muted).child(detail))
                }),
            None => div().text_xs().text_color(c.muted).child("No report yet."),
        };

        let mut footer = div().flex().flex_wrap().items_center().gap_1p5();
        if can_resume {
            let shell = self.shell.clone();
            footer = footer.child(ui::marked(
                "Resume helper",
                Button::new(
                    SharedString::from(format!("helper-resume-{child_id}")),
                    "Resume",
                )
                .variant(ButtonVariant::Secondary)
                .size(ButtonSize::Sm)
                .disabled(!ready)
                .on_click(move |_, _, cx| {
                    shell.send(
                        "Resuming the helper",
                        Command::ResumeRun { thread: child_id },
                        cx,
                    );
                }),
            ));
        }
        if can_pause {
            let shell = self.shell.clone();
            footer = footer.child(ui::marked(
                "Pause helper",
                Button::new(
                    SharedString::from(format!("helper-pause-{child_id}")),
                    "Pause",
                )
                .variant(ButtonVariant::Secondary)
                .size(ButtonSize::Sm)
                .disabled(!ready)
                .on_click(move |_, _, cx| {
                    shell.send(
                        "Pausing the helper",
                        Command::PauseRun { thread: child_id },
                        cx,
                    );
                }),
            ));
        }
        if running {
            let shell = self.shell.clone();
            footer = footer.child(ui::marked(
                "Stop helper",
                Button::new(
                    SharedString::from(format!("helper-stop-{child_id}")),
                    "Stop",
                )
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Sm)
                .disabled(!ready)
                .on_click(move |_, _, cx| {
                    shell.send(
                        "Stopping the helper",
                        Command::CancelRun { thread: child_id },
                        cx,
                    );
                }),
            ));
        }
        {
            let shell = self.shell.clone();
            footer = footer.child(ui::marked(
                "Open conversation",
                Button::new(
                    SharedString::from(format!("helper-open-{child_id}")),
                    "Open conversation",
                )
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Sm)
                .on_click(move |_, window, cx| {
                    shell.go(Place::Chat(Some(child_id)), window, cx);
                }),
            ));
        }

        div()
            .px_3()
            .pb_2()
            .child(
                div()
                    .id(SharedString::from(format!("helper-card-{child_id}")))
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
                            .items_center()
                            .gap_2()
                            .child(ui::chip("Helper", Tone::Accent, cx))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(c.text)
                                    .child(child.title.clone()),
                            )
                            .child(ui::status_pill(badge_label, tone, cx)),
                    )
                    .child(report_block)
                    .child(
                        div()
                            .id(SharedString::from(format!("helper-toggle-{child_id}")))
                            .debug_selector(move || disclosure_label.to_owned())
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .py_1()
                            .text_xs()
                            .text_color(c.muted)
                            .pressable(cx)
                            .hover(|d| d.text_color(c.text))
                            .child(
                                Icon::new(
                                    SharedString::from(format!("helper-chevron-{child_id}")),
                                    if self.expanded {
                                        IconName::ChevronDown
                                    } else {
                                        IconName::ChevronEnd
                                    },
                                )
                                .size(IconSize::Sm)
                                .decorative(),
                            )
                            .child(disclosure_label)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle(cx))),
                    )
                    .when(self.expanded, |card| {
                        let mut body = div()
                            .pl_3()
                            .border_l_2()
                            .border_color(c.border_subtle)
                            .flex()
                            .flex_col()
                            .gap_2();
                        if recent.is_empty() {
                            body = body.child(
                                div()
                                    .text_xs()
                                    .text_color(c.muted)
                                    .child("No messages yet."),
                            );
                        } else {
                            for (role, text) in recent {
                                let speaker = if role == Role::User {
                                    "Task or steering: "
                                } else {
                                    "Helper: "
                                };
                                body = body.child(
                                    div()
                                        .text_xs()
                                        .text_color(c.text)
                                        .child(format!("{speaker}{text}")),
                                );
                            }
                        }
                        if mode.is_some() {
                            body = body
                                .child(ui::filled(
                                    "Helper steer input",
                                    ui::text_frame().child(
                                        Textarea::new(&self.steer_input)
                                            .aria_label("Steer or message this helper")
                                            .disabled(!ready || self.sending),
                                    ),
                                ))
                                .child(
                                    div().flex().justify_start().child(ui::marked(
                                        send_selector,
                                        Button::new(
                                            SharedString::from(format!("helper-send-{child_id}")),
                                            send_label,
                                        )
                                        .variant(ButtonVariant::Primary)
                                        .size(ButtonSize::Sm)
                                        .disabled(!send_enabled)
                                        .on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.submit(window, cx);
                                            }),
                                        ),
                                    )),
                                );
                        }
                        if let Some(report) = &self.failure {
                            body = body.child(ui::problem("Message not sent", report, cx));
                        }
                        card.child(body)
                    })
                    .child(footer),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_and_waiting_outrank_running_in_helper_badge() {
        let mut thread = Thread::new("Audit".to_owned(), a206_core::Mode::Code);
        thread.state = RunState::Running;
        assert_eq!(badge_for(&thread).1, "Running");

        thread.held = true;
        assert_eq!(badge_for(&thread), (Tone::Warning, "Paused"));

        thread.held = false;
        thread.paused = true;
        assert_eq!(badge_for(&thread), (Tone::Warning, "Paused"));

        thread.paused = false;
        thread.approvals.push(a206_core::ApprovalRequest {
            id: Id::new_v4(),
            message: Id::new_v4(),
            call: "c".into(),
            tool: "t".into(),
            arguments: "{}".into(),
            digest: String::new(),
            capabilities: Default::default(),
            requested_at: 0,
        });
        assert_eq!(badge_for(&thread), (Tone::Warning, "Waiting on you"));
    }

    #[test]
    fn recent_messages_takes_last_four_non_empty_and_clips_safely() {
        let mut thread = Thread::new("Audit".to_owned(), a206_core::Mode::Code);
        for (i, text) in ["one", "", "two", "three", "four", &"é".repeat(CLIP)]
            .into_iter()
            .enumerate()
        {
            let role = if i % 2 == 0 {
                Role::User
            } else {
                Role::Assistant
            };
            thread.messages.push(a206_core::Message::new(
                role,
                text.to_owned(),
                0,
                CodingBackend::Native,
            ));
        }
        let msgs = recent_messages(&thread);
        assert_eq!(msgs.len(), 4);
        assert_eq!(msgs[0].1, "two");
        assert_eq!(msgs[1].1, "three");
        assert_eq!(msgs[2].1, "four");
        assert!(msgs[3].1.ends_with('…'));
        assert!(msgs[3].1.len() <= CLIP + '…'.len_utf8());

        let report = HelperReport {
            status: "Running suite".to_owned(),
            detail: None,
            progress: Some(75),
            at: 0,
            number: 1,
        };
        assert_eq!(report_line(&report), "Running suite (75%)");
    }
}
