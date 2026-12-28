//! One open conversation: its header, transcript, welcome state, plan
//! checklist, live running status & elapsed clock, structured failure notice
//! (with one-click recovery from broken external backends), pending requests,
//! and the composer.
use super::actions;
use super::composer::{Composer, Draft};
use super::helper_card::{self, HelperCard};
use super::message::{self, Act, Expanded, Part};
use super::timing;
use crate::pages::Shell;
use crate::places::{Place, Section};
use crate::trust;
use crate::ui::{self, Colors, Shades as _, Tone};
use crate::waiting::Waiting;
use a206_core::{CodingBackend, Id, PlanStatus, PlanStep, Role, RunState, Thread};
use future_css_gpui::HeadingLevel;
use future_css_gpui::IconName;
use future_css_gpui::components::{
    ButtonSize, ButtonVariant, EmptyState, Heading, Icon, IconButton, IconSize, TextRole,
};
use gpui_kit::component::progress::Progress;
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Context, Entity, FollowMode, FontWeight, ListAlignment, ListOffset, ListState,
    SharedString, Task, Window, div, list, px, relative,
};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

pub struct Conversation {
    id: Id,
    shell: Shell,
    composer: Entity<Composer>,
    waiting: Entity<Waiting>,
    transcript: ListState,
    /// Each message's id and a fingerprint of what it shows, to tell the
    /// list which rows changed.
    shown: Vec<(Id, u64)>,
    /// Digest of non-message conversation fields rendered around the transcript.
    meta_shown: u64,
    messages: Rc<Vec<a206_core::Message>>,
    turn_ends: Rc<Vec<Option<u64>>>,
    expanded: Expanded,
    /// Inline helper cards created for `helper_spawn` calls in this transcript.
    helpers: HashMap<Id, Entity<HelperCard>>,
    /// 1-second ticker active only while this conversation is running so the
    /// elapsed clock and streaming speed update live.
    clock_task: Option<Task<()>>,
    /// The message a search led to.
    pub(super) found: Option<Id>,
}

impl Conversation {
    pub fn new(id: Id, shell: Shell, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let gateway = shell.gateway.clone();
        let composer = cx.new(|cx| Composer::new(id, shell.clone(), window, cx));
        let waiting = cx.new(|cx| Waiting::new(id, shell.clone(), cx));
        let transcript = ListState::new(0, ListAlignment::Bottom, px(800.));
        transcript.set_follow_mode(FollowMode::Tail);
        cx.observe(&gateway, |this, _, cx| this.sync(cx)).detach();
        let mut conversation = Self {
            id,
            shell,
            composer,
            waiting,
            transcript,
            shown: vec![],
            meta_shown: 0,
            messages: Rc::new(vec![]),
            turn_ends: Rc::new(vec![]),
            expanded: Expanded::default(),
            helpers: HashMap::new(),
            clock_task: None,
            found: None,
        };
        conversation.sync(cx);
        conversation
    }

    pub fn focus_composer(&self, window: &mut Window, cx: &mut App) {
        let composer = self.composer.clone();
        composer.update(cx, |composer, cx| composer.focus(window, cx));
    }

    /// What is written and not sent.
    pub fn draft(&self, cx: &App) -> Option<Draft> {
        self.composer.read(cx).draft(cx)
    }

    /// Put `draft` back where it was written.
    pub fn write(&self, draft: Draft, window: &mut Window, cx: &mut App) {
        self.composer
            .update(cx, |composer, cx| composer.write(draft, window, cx));
    }

    /// Send `text`, which was written elsewhere.
    pub fn say(&self, text: String, window: &mut Window, cx: &mut App) {
        self.composer
            .update(cx, |composer, cx| composer.say(text, window, cx));
    }

    /// Bring `message` into view and mark it.
    pub fn reveal(&mut self, message: Id, cx: &mut Context<Self>) {
        let Some(at) = self.messages.iter().position(|m| m.id == message) else {
            return;
        };
        self.found = Some(message);
        self.transcript.pause_following_tail();
        self.transcript.scroll_to(ListOffset {
            item_ix: at,
            offset_in_item: px(0.),
        });
        cx.notify();
    }

    /// Bring the transcript up to date with the latest snapshot, telling the
    /// list only about the rows that changed, so a streamed token lays out
    /// its own message alone.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let active = {
            let gateway = self.shell.gateway.read(cx);
            let Some(thread) = gateway.snapshot.thread(self.id) else {
                self.clock_task = None;
                return;
            };
            let is_active = thread.state.is_active();
            let now: Vec<(Id, u64)> = thread
                .messages
                .iter()
                .map(|m| (m.id, fingerprint(m)))
                .collect();
            let meta = thread_meta_fingerprint(thread, &gateway.snapshot, gateway.ready());
            let mut changed_any = false;
            if now != self.shown {
                let common = self
                    .shown
                    .iter()
                    .zip(&now)
                    .take_while(|(a, b)| a.0 == b.0)
                    .count();
                let changed: Vec<usize> =
                    (0..common).filter(|i| self.shown[*i] != now[*i]).collect();
                if common < self.shown.len() || common < now.len() {
                    self.transcript
                        .splice(common..self.shown.len(), now.len() - common);
                }
                for i in changed {
                    self.transcript.splice(i..i + 1, 1);
                }
                self.turn_ends = Rc::new(timing::turn_ends(&thread.messages));
                self.messages = Rc::new(thread.messages.clone());
                self.shown = now;
                changed_any = true;
            }
            if meta != self.meta_shown {
                self.meta_shown = meta;
                changed_any = true;
            }
            if changed_any {
                cx.notify();
            }
            is_active
        };
        if active && self.clock_task.is_none() {
            self.clock_task = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }));
        } else if !active && self.clock_task.is_some() {
            self.clock_task = None;
        }
    }

    /// What the buttons in a message do.
    fn act(&self, cx: &mut Context<Self>) -> Act {
        let entity = cx.entity().downgrade();
        let (shell, id) = (self.shell.clone(), self.id);
        Rc::new(move |part: Part, window: &mut Window, cx: &mut App| {
            match &part {
                Part::Fork(message) => {
                    actions::fork(&shell, id, Some(*message), window, cx);
                    return;
                }
                Part::OpenPlace(place, target_id) => {
                    shell.show(*place, target_id.as_deref(), window, cx);
                    return;
                }
                _ => {}
            }
            entity
                .update(cx, |this, cx| {
                    let index = match &part {
                        Part::Reasoning(id) => {
                            if !this.expanded.reasoning.remove(id) {
                                this.expanded.reasoning.insert(*id);
                            }
                            this.messages.iter().position(|m| m.id == *id)
                        }
                        Part::Tool(call) => {
                            if !this.expanded.tools.remove(call) {
                                this.expanded.tools.insert(call.clone());
                            }
                            this.messages
                                .iter()
                                .position(|m| contains_tool_call(&m.tool_calls, call))
                        }
                        Part::GraphSteps(call) => {
                            if !this.expanded.graphs.remove(call) {
                                this.expanded.graphs.insert(call.clone());
                            }
                            this.messages
                                .iter()
                                .position(|m| contains_tool_call(&m.tool_calls, call))
                        }
                        Part::Fork(_) | Part::OpenPlace(_, _) => None,
                    };
                    if let Some(index) = index {
                        this.transcript.splice(index..index + 1, 1);
                    }
                    cx.notify();
                })
                .ok();
        })
    }

    fn header(&self, thread: &Thread, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::of(cx);
        let (icon, tone, words) = state_of(thread);
        let pinned = self
            .shell
            .gateway
            .read(cx)
            .settings()
            .pinned_threads
            .contains(&thread.id);
        let id = thread.id;
        let shell = self.shell.clone();
        let backend_chip = (thread.backend != CodingBackend::Native).then(|| {
            let label = match (thread.backend, thread.acp_agent.as_deref()) {
                (CodingBackend::Acp, Some(agent)) => agent.to_owned(),
                (other, _) => other.label().to_owned(),
            };
            ui::chip(label, Tone::Accent, cx)
        });
        div()
            .flex()
            .items_center()
            .gap_3()
            .px_5()
            .h(px(52.))
            .flex_none()
            .border_b_1()
            .border_color(c.border_subtle)
            .bg(c.surface)
            .child(
                Icon::new("conversation-state", icon)
                    .size(IconSize::Md)
                    .color(tone.text(&c))
                    .decorative(),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Heading::new("page-title", HeadingLevel::H1, thread.title.clone())
                        .role(TextRole::Heading5)
                        .truncate(true),
                ),
            )
            .children(backend_chip)
            .child(crate::ui::status_pill(words, tone, cx))
            .when(thread.annotations.archived, |header| {
                header.child(crate::ui::chip("Archived", Tone::Neutral, cx))
            })
            .child(
                IconButton::new(
                    "pin-conversation",
                    IconName::Pin,
                    crate::ui::name(if pinned { "Unpin" } else { "Pin" }),
                )
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Sm)
                .pressed(pinned)
                .on_click(cx.listener(move |this, _, _, cx| {
                    actions::pin(&this.shell, id, cx);
                })),
            )
            .child(
                IconButton::new(
                    "conversation-details",
                    IconName::Info,
                    crate::ui::name("Details"),
                )
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Sm)
                .on_click(cx.listener(move |this, _, window, cx| {
                    crate::details::open(&this.shell, id, window, cx);
                })),
            )
            .child(crate::ui::more("More", true, move |menu, _, cx| {
                actions::menu(menu, &shell, id, cx)
            }))
    }
    fn ensure_helper_cards(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut needed = Vec::new();
        for message in self.messages.iter() {
            collect_helper_ids(&message.tool_calls, &mut needed);
        }
        for child_id in needed {
            if self.helpers.contains_key(&child_id) {
                continue;
            }
            let shell = self.shell.clone();
            let weak = cx.entity().downgrade();
            let on_layout: Rc<dyn Fn(&mut App)> = Rc::new(move |cx| {
                weak.update(cx, |this, cx| {
                    if let Some(index) = this
                        .messages
                        .iter()
                        .position(|m| contains_helper(&m.tool_calls, child_id))
                    {
                        this.transcript.splice(index..index + 1, 1);
                        cx.notify();
                    }
                })
                .ok();
            });
            let parent_id = self.id;
            let card =
                cx.new(|cx| HelperCard::new(parent_id, child_id, shell, on_layout, window, cx));
            self.helpers.insert(child_id, card);
        }
    }
}

fn collect_helper_ids(calls: &[a206_core::ToolCall], out: &mut Vec<Id>) {
    for call in calls {
        if let Some(id) = helper_card::spawned_helper_id(call) {
            out.push(id);
        }
        collect_helper_ids(&call.steps, out);
    }
}

fn contains_helper(calls: &[a206_core::ToolCall], target: Id) -> bool {
    calls.iter().any(|call| {
        helper_card::spawned_helper_id(call) == Some(target) || contains_helper(&call.steps, target)
    })
}

fn contains_tool_call(calls: &[a206_core::ToolCall], target: &str) -> bool {
    calls
        .iter()
        .any(|c| c.id == target || contains_tool_call(&c.steps, target))
}

/// A digest of non-message conversation state shown around the transcript so
/// header, backend, plan, error, trust, and waiting updates re-render promptly.
fn thread_meta_fingerprint(thread: &Thread, snapshot: &a206_core::Snapshot, ready: bool) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    thread.title.hash(&mut hasher);
    std::mem::discriminant(&thread.state).hash(&mut hasher);
    thread.stopped_by_lock.hash(&mut hasher);
    std::mem::discriminant(&thread.backend).hash(&mut hasher);
    thread.acp_agent.hash(&mut hasher);
    thread
        .backend_path_failure
        .as_ref()
        .map(|f| (std::mem::discriminant(&f.backend), f.acp_agent.as_deref()))
        .hash(&mut hasher);
    thread
        .model
        .as_ref()
        .map(|m| (m.provider, m.model.as_str()))
        .hash(&mut hasher);
    thread.project.hash(&mut hasher);
    let project_trusted = snapshot
        .projects
        .iter()
        .find(|p| Some(p.id) == thread.project)
        .map(|p| trust::trusted(snapshot, p));
    project_trusted.hash(&mut hasher);
    thread.annotations.archived.hash(&mut hasher);
    thread.held.hash(&mut hasher);
    thread.paused.hash(&mut hasher);
    thread.backend_activity.hash(&mut hasher);
    thread
        .error
        .as_ref()
        .map(|e| (e.kind, e.message.as_str()))
        .hash(&mut hasher);
    thread.plan.len().hash(&mut hasher);
    for step in &thread.plan {
        std::mem::discriminant(&step.status).hash(&mut hasher);
        step.text.hash(&mut hasher);
    }
    a206_core::waiting::count(thread).hash(&mut hasher);
    snapshot
        .settings
        .pinned_threads
        .contains(&thread.id)
        .hash(&mut hasher);
    (!snapshot.settings.providers.is_empty()).hash(&mut hasher);
    ready.hash(&mut hasher);
    hasher.finish()
}

/// A digest of what a message shows, to notice a change.
fn fingerprint(message: &a206_core::Message) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    message.text.len().hash(&mut hasher);
    message.reasoning.len().hash(&mut hasher);
    message.reasoning_shortened.hash(&mut hasher);
    message.tool_calls.len().hash(&mut hasher);
    for call in &message.tool_calls {
        fingerprint_call(call, &mut hasher);
    }
    message
        .timing
        .as_ref()
        .and_then(|t| t.finished)
        .hash(&mut hasher);
    hasher.finish()
}

fn fingerprint_call(call: &a206_core::ToolCall, hasher: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    format!("{:?}", call.state).hash(hasher);
    call.output.as_ref().map(String::len).hash(hasher);
    call.error.is_some().hash(hasher);
    call.timing.and_then(|t| t.finished).hash(hasher);
    call.steps.len().hash(hasher);
    for step in &call.steps {
        fingerprint_call(step, hasher);
    }
}

/// A thread's state as an icon, a tone and words.
pub fn state_of(thread: &Thread) -> (IconName, Tone, &'static str) {
    if a206_core::waiting::count(thread) > 0 {
        return (IconName::Bell, Tone::Warning, "Waiting for you");
    }
    match thread.state {
        RunState::Running => (IconName::Play, Tone::Info, "Running"),
        RunState::Cancelling => (IconName::Stop, Tone::Warning, "Stopping"),
        RunState::Failed => (IconName::Error, Tone::Danger, "Failed"),
        RunState::Complete => (IconName::Success, Tone::Success, "Done"),
        RunState::Cancelled => (IconName::Stop, Tone::Neutral, "Stopped"),
        RunState::Idle => (IconName::Send, Tone::Neutral, "Idle"),
    }
}

/// `thread` without its messages, for the parts around the transcript.
pub fn without_messages(thread: &Thread) -> Thread {
    Thread {
        messages: Vec::new(),
        ..thread.clone()
    }
}

/// Render the conversation's `plan_update` checklist card.
fn plan_card(plan: &[PlanStep], cx: &App) -> gpui_kit::Div {
    let c = Colors::of(cx);
    let done = plan
        .iter()
        .filter(|step| step.status == PlanStatus::Done)
        .count();
    let total = plan.len();
    let pct = if total > 0 {
        (done as f32 / total as f32 * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
    let mut card = div()
        .mx_6()
        .mt_2()
        .p_3()
        .rounded_lg()
        .border_1()
        .border_color(c.card_border)
        .bg(c.card)
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_sm()
                .child(div().font_weight(FontWeight::SEMIBOLD).child("Plan"))
                .child(ui::small(format!("{done} of {total} done"), cx)),
        )
        .child(
            Progress::new("plan-progress")
                .accessibility_label("Plan steps done")
                .value(pct),
        );
    let mut steps = div().flex().flex_col().gap_1();
    for step in plan {
        let tone = match step.status {
            PlanStatus::Done => Tone::Success,
            PlanStatus::InProgress => Tone::Accent,
            PlanStatus::Pending => Tone::Neutral,
        };
        steps = steps.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_xs()
                .child(ui::chip(step.status.label(), tone, cx))
                .child(div().text_color(c.text).child(step.text.clone())),
        );
    }
    card = card.child(
        div()
            .id("plan-steps")
            .max_h(px(140.))
            .overflow_y_scroll()
            .child(steps),
    );
    card
}

/// Live activity line while a conversation is running.
fn running_status_bar(thread: &Thread, cx: &App) -> gpui_kit::Div {
    let c = Colors::of(cx);
    let step = (!thread.held && !thread.paused)
        .then(|| timing::current_step(thread))
        .flatten();
    let label = step
        .as_ref()
        .map(|s| s.label.clone())
        .unwrap_or_else(|| timing::run_status_label(thread));
    let run_start = timing::run_started(thread);
    let clock = timing::clock_summary(step.as_ref(), run_start, timing::now_millis());
    let tone = if thread.held || thread.paused {
        Tone::Warning
    } else {
        Tone::Info
    };
    div()
        .mx_6()
        .mt_2()
        .px_3()
        .py_2()
        .rounded_md()
        .border_1()
        .border_color(c.border_subtle)
        .bg(tone.subtle(&c))
        .flex()
        .items_center()
        .gap_2()
        .text_xs()
        .child(div().size(px(7.)).rounded_full().bg(tone.fill(&c)))
        .child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .text_color(tone.text(&c))
                .child(label),
        )
        .child(div().flex_1())
        .children(clock.map(|text| div().text_color(c.muted).child(SharedString::from(text))))
}

impl Render for Conversation {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_helper_cards(window, cx);
        let c = Colors::of(cx);
        let snapshot = self.shell.gateway.read(cx).snapshot.clone();
        let Some(full_thread) = snapshot.thread(self.id) else {
            return div().into_any_element();
        };
        let running = full_thread.state.is_active();
        let live_bar = running.then(|| running_status_bar(full_thread, cx));
        let thread = without_messages(full_thread);
        let messages = self.messages.clone();
        let turn_ends = self.turn_ends.clone();
        let act = self.act(cx);
        let entity = cx.entity().downgrade();
        let (found, mark) = (self.found, c.accent_subtle);
        let error = thread
            .error
            .clone()
            .filter(|_| !running && thread.state == RunState::Failed);
        let project = snapshot
            .projects
            .iter()
            .find(|project| Some(project.id) == thread.project);
        let restricted = project
            .filter(|project| !trust::trusted(&snapshot, project))
            .map(|project| trust::banner(&self.shell, project, cx));

        let has_providers = !snapshot.settings.providers.is_empty();
        let needs_provider =
            thread.model.is_none() && thread.backend != CodingBackend::Acp && !has_providers;

        let transcript_body = if messages.is_empty() {
            let body = if thread.model.is_some() || thread.backend == CodingBackend::Acp {
                "Write a message below to begin."
            } else if needs_provider {
                "Connect a model provider first to choose a model and start chatting."
            } else {
                "Choose a provider and a model below to start chatting."
            };
            let shell = self.shell.clone();
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .items_center()
                .justify_center()
                .p_6()
                .child(
                    EmptyState::new("chat-empty", "New conversation")
                        .icon(IconName::Send)
                        .description(body)
                        .when(needs_provider, |empty| {
                            empty.action(ui::button(
                                "chat-add-connection",
                                "Add a connection",
                                ButtonVariant::Primary,
                                true,
                                move |_, window, cx| {
                                    shell.go(Place::Settings(Section::Connections), window, cx);
                                },
                            ))
                        }),
                )
                .into_any_element()
        } else {
            let snap_for_list = snapshot.clone();
            let last_msg_id = messages.last().map(|m| m.id);
            div()
                .flex_1()
                .min_h_0()
                .child(
                    list(self.transcript.clone(), move |index, _window, cx| {
                        let Some(message) = messages.get(index) else {
                            return div().into_any_element();
                        };
                        let Some(view) = entity.upgrade() else {
                            return div().into_any_element();
                        };
                        let view_ref = view.read(cx);
                        let expanded = &view_ref.expanded;
                        let helpers = &view_ref.helpers;
                        let live_reasoning = running
                            && message.role == Role::Assistant
                            && message.text.is_empty()
                            && message.tool_calls.is_empty()
                            && last_msg_id == Some(message.id);
                        let ran_ms = turn_ends.get(index).copied().flatten();
                        let ctx = message::Context {
                            snapshot: &snap_for_list,
                            helpers,
                            live_reasoning,
                            ran_ms,
                        };
                        let shown = message::render(message, expanded, &ctx, act.clone(), cx);
                        if found != Some(message.id) {
                            return shown;
                        }
                        div()
                            .border_l_4()
                            .border_color(mark)
                            .child(shown)
                            .into_any_element()
                    })
                    .size_full(),
                )
                .into_any_element()
        };

        let failure_notice = error.map(|error| {
            let configure_backend = thread
                .backend_path_failure
                .as_ref()
                .filter(|failed| {
                    failed.backend != CodingBackend::Native
                        && failed.backend == thread.backend
                        && failed.acp_agent == thread.acp_agent
                })
                .and_then(|failed| {
                    snapshot
                        .settings
                        .backends
                        .iter()
                        .find(|b| b.serves(failed.backend, failed.acp_agent.as_deref()))
                        .cloned()
                })
                .map(|backend| {
                    let shell = self.shell.clone();
                    let label = match &backend.agent {
                        Some(agent) => format!("Configure {}…", agent.label),
                        None => format!("Configure {}…", backend.kind.label()),
                    };
                    let ready = self.shell.gateway.read(cx).ready();
                    div().flex().items_center().child(ui::button(
                        "chat-configure-backend",
                        label,
                        ButtonVariant::Secondary,
                        ready,
                        move |_, window, cx| {
                            crate::providers::edit_coding_agent(&shell, &backend, true, window, cx);
                        },
                    ))
                });
            div()
                .mx_6()
                .mt_2()
                .flex()
                .flex_col()
                .gap_2()
                .child(ui::problem(
                    if thread.stopped_by_lock {
                        "Stopped"
                    } else {
                        "Run failed"
                    },
                    &error,
                    cx,
                ))
                .children(
                    actions::continues(
                        &self.shell,
                        &thread,
                        {
                            let composer = self.composer.clone();
                            move |cx| composer.read(cx).settled(cx)
                        },
                        cx,
                    )
                    .map(|button| div().flex().child(button)),
                )
                .children(configure_backend)
        });

        let plan = (!thread.plan.is_empty()).then(|| plan_card(&thread.plan, cx));

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(c.canvas)
            .child(self.header(&thread, cx))
            .child(transcript_body)
            .children(plan)
            .children(live_bar)
            .children(failure_notice)
            .children(restricted)
            .when(a206_core::waiting::count(&thread) > 0, |view| {
                // Tall requests scroll, so the transcript and the composer
                // stay in view.
                view.child(
                    div()
                        .id("waiting")
                        .flex_none()
                        .max_h(relative(0.5))
                        .overflow_y_scroll()
                        .px_6()
                        .pt_2()
                        .child(self.waiting.clone()),
                )
            })
            .child(self.composer.clone())
            .into_any_element()
    }
}
