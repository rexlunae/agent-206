//! One open conversation: its header, transcript, what it waits on, and
//! the composer.
use super::actions;
use super::composer::Composer;
use super::message::{self, Act, Expanded, Part};
use crate::pages::Shell;
use crate::trust;
use crate::ui::{Colors, Shades as _, Tone};
use crate::waiting::{self, Waiting};
use a206_core::{Id, Thread};
use future_css_gpui::HeadingLevel;
use future_css_gpui::IconName;
use future_css_gpui::components::{
    ButtonSize, ButtonVariant, Heading, Icon, IconButton, IconSize, TextRole,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Context, Entity, FollowMode, ListAlignment, ListState, Window, div, list, px, relative,
};
use std::rc::Rc;

pub struct Conversation {
    id: Id,
    shell: Shell,
    composer: Entity<Composer>,
    waiting: Entity<Waiting>,
    transcript: ListState,
    /// Each message's id and a fingerprint of what it shows, to tell the
    /// list which rows changed.
    shown: Vec<(Id, u64)>,
    messages: Rc<Vec<a206_core::Message>>,
    expanded: Expanded,
}

impl Conversation {
    pub fn new(id: Id, shell: Shell, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let gateway = shell.gateway.clone();
        let composer = cx.new(|cx| Composer::new(id, gateway.clone(), window, cx));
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
            messages: Rc::new(vec![]),
            expanded: Expanded::default(),
        };
        conversation.sync(cx);
        conversation
    }

    pub fn focus_composer(&self, window: &mut Window, cx: &mut App) {
        let composer = self.composer.clone();
        composer.update(cx, |composer, cx| composer.focus(window, cx));
    }

    /// Bring the transcript up to date with the latest snapshot, telling the
    /// list only about the rows that changed, so a streamed token lays out
    /// its own message alone.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let gateway = self.shell.gateway.read(cx);
        let Some(thread) = gateway.snapshot.thread(self.id) else {
            return;
        };
        let now: Vec<(Id, u64)> = thread
            .messages
            .iter()
            .map(|m| (m.id, fingerprint(m)))
            .collect();
        if now == self.shown {
            return;
        }
        let common = self
            .shown
            .iter()
            .zip(&now)
            .take_while(|(a, b)| a.0 == b.0)
            .count();
        let changed: Vec<usize> = (0..common).filter(|i| self.shown[*i] != now[*i]).collect();
        if common < self.shown.len() || common < now.len() {
            self.transcript
                .splice(common..self.shown.len(), now.len() - common);
        }
        for i in changed {
            self.transcript.splice(i..i + 1, 1);
        }
        self.messages = Rc::new(thread.messages.clone());
        self.shown = now;
        cx.notify();
    }

    /// What the buttons in a message do.
    fn act(&self, cx: &mut Context<Self>) -> Act {
        let entity = cx.entity().downgrade();
        let (shell, id) = (self.shell.clone(), self.id);
        Rc::new(move |part: Part, window: &mut Window, cx: &mut App| {
            if let Part::Fork(message) = part {
                actions::fork(&shell, id, Some(message), window, cx);
                return;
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
                                .position(|m| m.tool_calls.iter().any(|t| &t.id == call))
                        }
                        // Handled above, without a change here.
                        Part::Fork(_) => None,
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
}

/// A digest of what a message shows, to notice a change.
fn fingerprint(message: &a206_core::Message) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    message.text.len().hash(&mut hasher);
    message.reasoning.len().hash(&mut hasher);
    message.tool_calls.len().hash(&mut hasher);
    for call in &message.tool_calls {
        format!("{:?}", call.state).hash(&mut hasher);
        call.output.as_ref().map(String::len).hash(&mut hasher);
        call.error.is_some().hash(&mut hasher);
    }
    message
        .timing
        .as_ref()
        .and_then(|t| t.finished)
        .hash(&mut hasher);
    hasher.finish()
}

/// A thread's state as an icon, a tone and words.
pub fn state_of(thread: &Thread) -> (IconName, Tone, &'static str) {
    if waiting::count(thread) > 0 {
        return (IconName::Bell, Tone::Warning, "Waiting for you");
    }
    match thread.state {
        a206_core::RunState::Running => (IconName::Play, Tone::Info, "Running"),
        a206_core::RunState::Cancelling => (IconName::Stop, Tone::Warning, "Stopping"),
        a206_core::RunState::Failed => (IconName::Error, Tone::Danger, "Failed"),
        a206_core::RunState::Complete => (IconName::Success, Tone::Success, "Done"),
        a206_core::RunState::Cancelled => (IconName::Stop, Tone::Neutral, "Stopped"),
        a206_core::RunState::Idle => (IconName::Send, Tone::Neutral, "Idle"),
    }
}

/// `thread` without its messages, for the parts around the transcript.
pub fn without_messages(thread: &Thread) -> Thread {
    Thread {
        messages: Vec::new(),
        ..thread.clone()
    }
}

impl Render for Conversation {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::of(cx);
        let Some(thread) = self
            .shell
            .gateway
            .read(cx)
            .snapshot
            .thread(self.id)
            .map(without_messages)
        else {
            return div().into_any_element();
        };
        let messages = self.messages.clone();
        let act = self.act(cx);
        let entity = cx.entity().downgrade();
        let error = thread.error.clone();
        let snapshot = &self.shell.gateway.read(cx).snapshot;
        let project = snapshot
            .projects
            .iter()
            .find(|project| Some(project.id) == thread.project);
        let restricted = project
            .filter(|project| !trust::trusted(snapshot, project))
            .map(|project| trust::banner(&self.shell, project, cx));
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(c.canvas)
            .child(self.header(&thread, cx))
            .child(
                div().flex_1().min_h_0().child(
                    list(self.transcript.clone(), move |index, _window, cx| {
                        let Some(message) = messages.get(index) else {
                            return div().into_any_element();
                        };
                        let Some(view) = entity.upgrade() else {
                            return div().into_any_element();
                        };
                        let expanded = &view.read(cx).expanded;
                        message::render(message, expanded, act.clone(), cx)
                    })
                    .size_full(),
                ),
            )
            .children(error.map(|error| {
                div()
                    .mx_6()
                    .mt_2()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(c.danger_subtle)
                    .text_color(c.danger_text)
                    .text_sm()
                    .child(format!("The run failed: {error}"))
            }))
            .children(restricted)
            .when(waiting::count(&thread) > 0, |view| {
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
