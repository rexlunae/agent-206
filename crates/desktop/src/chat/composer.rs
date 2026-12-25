//! The composer: one growing text field with its controls in a toolbar
//! beneath: model, mode, reasoning effort, context used, and send or stop.
use crate::gateway::Gateway;
use crate::models::pick::{ModelPick, Now, Picked};
use crate::ui::{self, Colors};
use a206_core::{CodingBackend, Command, Id, Mode, ModelKey, Snapshot, Thread};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonSize, ButtonVariant, IconButton};
use gpui_kit::component::Sizable;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::prelude::*;
use gpui_kit::{
    Anchor, App, Context, Entity, FocusHandle, Focusable, SharedString, Window, div, px,
};

pub struct Composer {
    thread: Id,
    gateway: Entity<Gateway>,
    pub text: Entity<TextareaState>,
    pick: Entity<ModelPick>,
}

impl Composer {
    pub fn new(
        thread: Id,
        gateway: Entity<Gateway>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let text = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 12)
                .submit_on_enter(true)
                .placeholder("Message")
        });
        cx.subscribe_in(
            &text,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { shift: false, .. } => this.send(window, cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            },
        )
        .detach();
        cx.observe_in(&gateway, window, |this, _, window, cx| {
            this.follow(window, cx);
            cx.notify();
        })
        .detach();
        let pick = cx.new(|cx| ModelPick::new(&gateway, Now::default(), None, window, cx));
        cx.observe(&pick, |_, _, cx| cx.notify()).detach();
        cx.subscribe_in(&pick, window, |this, _, picked, window, cx| {
            this.picked(picked, window, cx);
        })
        .detach();
        let mut composer = Self {
            thread,
            gateway,
            text,
            pick,
        };
        composer.follow(window, cx);
        composer
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.text.read(cx).focus_handle(cx).focus(window, cx);
    }

    /// Whether the conversation takes a message now; a draft waits here
    /// otherwise.
    fn can_send(&self, cx: &App) -> bool {
        let gateway = self.gateway.read(cx);
        gateway.ready()
            // Not to a provider that is no longer the one shown.
            && self.pick.read(cx).settled()
            && gateway
                .snapshot
                .thread(self.thread)
                .is_some_and(|t| has_a_model(t) && !t.state.is_active())
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.text.read(cx).value().trim_end().to_owned();
        if text.trim().is_empty() || !self.can_send(cx) {
            return;
        }
        self.text
            .update(cx, |state, cx| state.set_value("", window, cx));
        let thread = self.thread;
        let draft = text.clone();
        let input = self.text.clone();
        let window_handle = window.window_handle();
        self.gateway.update(cx, |gateway, cx| {
            gateway.call(
                "Sending the message",
                Command::Send {
                    thread,
                    text,
                    attachments: vec![],
                    images: vec![],
                },
                cx,
                move |_, result, cx| {
                    if result.is_err() {
                        // Nothing was sent: give the words back, before any
                        // written since.
                        window_handle
                            .update(cx, |_, window, cx| {
                                input.update(cx, |state, cx| {
                                    let since = state.value();
                                    let words = if since.is_empty() {
                                        draft
                                    } else {
                                        format!("{draft}\n{since}")
                                    };
                                    state.set_value(words, window, cx);
                                });
                            })
                            .ok();
                    }
                },
            );
        });
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        let thread = self.thread;
        self.gateway.update(cx, |gateway, cx| {
            gateway.send("Stopping the run", Command::CancelRun { thread }, cx);
        });
    }

    /// Do what the user picked in the menus of providers and models.
    fn picked(&mut self, picked: &Picked, window: &Window, cx: &mut Context<Self>) {
        let gateway = self.gateway.clone();
        let Some(thread) = gateway.read(cx).snapshot.thread(self.thread) else {
            return;
        };
        let id = thread.id;
        let (command, then) = match picked {
            Picked::Nothing => return,
            Picked::Agent(agent) => {
                let command = Command::SetAcpAgent {
                    thread: id,
                    agent: agent.clone(),
                    capabilities: thread.kept_on(CodingBackend::Acp),
                };
                (command, None)
            }
            Picked::Model(model) => {
                let command = Command::ConfigureThread {
                    id,
                    mode: thread.mode,
                    model: Some(model.clone()),
                    subagent_models: thread.subagent_models.clone(),
                };
                // Only a chosen model takes the place of a coding agent.
                let native = (thread.backend == CodingBackend::Acp).then(|| Command::SetBackend {
                    thread: id,
                    backend: CodingBackend::Native,
                    capabilities: thread.kept_on(CodingBackend::Native),
                });
                (command, native)
            }
        };
        let (pick, handle) = (self.pick.clone(), window.window_handle());
        // Once the gateway is free: the menus read it.
        let refused = move |cx: &mut App| {
            cx.defer(move |cx| {
                handle
                    .update(cx, |_, window, cx| {
                        pick.update(cx, |pick, cx| pick.reset(window, cx));
                    })
                    .ok();
            });
        };
        const DOING: &str = "Changing the model";
        gateway.update(cx, |gateway, cx| {
            gateway.call(DOING, command, cx, move |gateway, result, cx| {
                match (result, then) {
                    (Err(_), _) => refused(cx),
                    (Ok(_), None) => {}
                    (Ok(_), Some(then)) => gateway.call(DOING, then, cx, move |_, result, cx| {
                        if result.is_err() {
                            refused(cx);
                        }
                    }),
                }
            });
        });
    }

    /// Have the menus of providers and models show what answers now.
    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let gateway = self.gateway.read(cx);
        let Some(thread) = gateway.snapshot.thread(self.thread) else {
            return;
        };
        let agent = (thread.backend == CodingBackend::Acp).then(|| {
            let agent = thread.acp_agent.clone();
            agent.unwrap_or_else(|| thread.backend.label().to_owned())
        });
        let now = Now {
            model: thread.model.clone(),
            agent,
        };
        // A helper keeps what it was started with, and an agent under the
        // user's own sign-in does not answer a messenger chat.
        let helper = thread.parent.is_some();
        let offered = !helper && thread.chat.is_none();
        self.pick.update(cx, |pick, cx| {
            pick.agents(offered, helper);
            pick.follow(now, window, cx);
        });
    }

    fn mode_menu(&self, thread: &Thread) -> gpui_kit::AnyElement {
        let current = thread.mode;
        let thread_id = thread.id;
        let model = thread.model.clone();
        let subagents = thread.subagent_models.clone();
        let gateway = self.gateway.clone();
        Button::new("mode-menu")
            .outline()
            .small()
            .dropdown_caret(true)
            .label(current.label())
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                for mode in Mode::ALL {
                    let gateway = gateway.clone();
                    let model = model.clone();
                    let subagents = subagents.clone();
                    menu = menu.item(
                        PopupMenuItem::new(mode.label())
                            .checked(mode == current)
                            .on_click(move |_, _, cx| {
                                let model = model.clone();
                                let subagents = subagents.clone();
                                gateway.update(cx, |gateway, cx| {
                                    gateway.send(
                                        "Changing the mode",
                                        Command::ConfigureThread {
                                            id: thread_id,
                                            mode,
                                            model,
                                            subagent_models: subagents,
                                        },
                                        cx,
                                    );
                                });
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }

    fn effort_menu(&self, thread: &Thread, cx: &mut Context<Self>) -> Option<gpui_kit::AnyElement> {
        let gateway = self.gateway.read(cx);
        let key = thread.model.as_ref()?;
        let efforts = gateway
            .snapshot
            .catalogs
            .iter()
            .find(|c| c.provider == key.provider)?
            .models
            .iter()
            .find(|m| m.key == *key)?
            .reasoning_efforts
            .clone();
        if efforts.is_empty() {
            return None;
        }
        let current = thread.effort.clone();
        let thread_id = thread.id;
        let entity = self.gateway.clone();
        let label = match &current {
            Some(effort) => format!("Effort: {effort}"),
            None => "Effort: default".to_owned(),
        };
        Some(
            Button::new("effort-menu")
                .outline()
                .small()
                .dropdown_caret(true)
                .label(label)
                .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                    let options = std::iter::once(None).chain(efforts.iter().cloned().map(Some));
                    for effort in options {
                        let gateway = entity.clone();
                        let words = effort.clone().unwrap_or_else(|| "Default".to_owned());
                        let checked = effort == current;
                        menu = menu.item(PopupMenuItem::new(words).checked(checked).on_click(
                            move |_, _, cx| {
                                let effort = effort.clone();
                                gateway.update(cx, |gateway, cx| {
                                    gateway.send(
                                        "Changing the effort",
                                        Command::SetEffort {
                                            thread: thread_id,
                                            effort,
                                        },
                                        cx,
                                    );
                                });
                            },
                        ));
                    }
                    menu
                })
                .into_any_element(),
        )
    }
}

/// Whether `thread` has a model to answer with. An ACP agent chooses its own.
fn has_a_model(thread: &Thread) -> bool {
    thread.model.is_some() || thread.backend == CodingBackend::Acp
}

/// What answers in `thread`: its model, or the ACP agent that chooses one
/// itself. `None` until a model is chosen.
pub fn answers_with(thread: &Thread, snapshot: &Snapshot) -> Option<String> {
    if thread.backend != CodingBackend::Acp {
        return thread.model.as_ref().map(|key| model_label(key, snapshot));
    }
    let agent = thread.acp_agent.as_ref().map(|id| {
        snapshot
            .settings
            .backends
            .iter()
            .filter_map(|backend| backend.agent.as_ref())
            .find(|agent| agent.id == *id)
            .map_or_else(|| id.clone(), |agent| agent.label.clone())
    });
    Some(agent.unwrap_or_else(|| thread.backend.label().to_owned()))
}

/// "Model · Provider", from the catalog when it lists the model.
pub fn model_label(key: &ModelKey, snapshot: &Snapshot) -> String {
    let provider = snapshot
        .settings
        .providers
        .iter()
        .find(|p| p.id == key.provider)
        .map(|p| p.label.clone());
    let name = snapshot
        .catalogs
        .iter()
        .find(|c| c.provider == key.provider)
        .and_then(|c| c.models.iter().find(|m| m.key == *key))
        .map(|m| m.name.clone())
        .unwrap_or_else(|| key.model.clone());
    match provider {
        Some(provider) => format!("{name} · {provider}"),
        None => name,
    }
}

/// "12k of 200k tokens", from the latest request and the model's limit.
pub fn context_words(thread: &Thread, snapshot: &Snapshot) -> Option<String> {
    let used = thread.usage.as_ref()?.input_tokens?;
    let limit = thread.model.as_ref().and_then(|key| {
        snapshot
            .catalogs
            .iter()
            .find(|c| c.provider == key.provider)?
            .models
            .iter()
            .find(|m| m.key == *key)?
            .context_limit
    });
    Some(match limit {
        Some(limit) => format!("{} of {} tokens", short(used), short(limit)),
        None => format!("{} tokens", short(used)),
    })
}

/// A token count in few characters: 950, 1.2k, 131k, 2.0M.
pub fn short(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if (1_000..10_000).contains(&n) {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else if n >= 10_000 {
        format!("{:.0}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

impl Focusable for Composer {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.text.read(cx).focus_handle(cx)
    }
}

impl Render for Composer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::of(cx);
        let gateway = self.gateway.read(cx);
        let Some(thread) = gateway
            .snapshot
            .thread(self.thread)
            .map(crate::chat::conversation::without_messages)
        else {
            return div();
        };
        let running = thread.state.is_active();
        let context = context_words(&thread, &gateway.snapshot);
        let has_model = has_a_model(&thread);
        let sendable = self.can_send(cx) && !self.text.read(cx).value().trim().is_empty();
        let action = if running {
            IconButton::new("stop-run", IconName::Stop, crate::ui::name("Stop"))
                .variant(ButtonVariant::Secondary)
                .size(ButtonSize::Sm)
                .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
                .into_any_element()
        } else {
            IconButton::new("send-message", IconName::Send, crate::ui::name("Send"))
                .variant(ButtonVariant::Primary)
                .size(ButtonSize::Sm)
                .disabled(!sendable)
                .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)))
                .into_any_element()
        };
        let effort = self.effort_menu(&thread, cx);
        let picks = self.pick.update(cx, |pick, cx| {
            div()
                .flex()
                .items_center()
                .gap_1()
                .min_w_0()
                .child(pick.provider_menu(cx))
                .children(
                    pick.model_menu(cx)
                        .map(|menu| div().w(px(200.)).child(menu)),
                )
                .children(pick.read_again(cx))
        });
        let pick = self.pick.read(cx);
        let unread = pick.failure(cx).cloned();
        let waits = has_model && !pick.settled();
        let mode_menu = self.mode_menu(&thread);
        div()
            .px_6()
            .pb_4()
            .pt_2()
            .flex_none()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .rounded_lg()
                    .border_1()
                    .border_color(c.border)
                    .bg(c.composer)
                    .child(ui::sends_on_enter().px_2().pt_2().child(ui::filled(
                        "Message",
                        Textarea::new(&self.text).appearance(false),
                    )))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .pb_2()
                            .child(picks)
                            .child(mode_menu)
                            .children(effort)
                            .child(div().flex_1())
                            .children(context.map(|words| {
                                div()
                                    .text_xs()
                                    .text_color(c.muted)
                                    .px_2()
                                    .child(SharedString::from(words))
                            }))
                            .child(action),
                    ),
            )
            .children(unread.map(|report| {
                div()
                    .pt_2()
                    .child(ui::problem("The models could not be read", &report, cx))
            }))
            .when(!has_model || waits, |composer| {
                composer.child(
                    div()
                        .pt_1()
                        .text_xs()
                        .text_color(c.warning_text)
                        .child("Choose a model to send."),
                )
            })
    }
}
