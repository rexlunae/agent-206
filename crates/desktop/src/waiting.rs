//! What a run waits on, as cards the user answers in place: tool approvals,
//! questions, folder requests and changes an agent asks for. The open
//! conversation and the Inbox show the same cards.
//!
//! Nothing here decides by itself: each button sends the user's own command,
//! and the gateway checks the answer again.
use crate::pages::Shell;
use crate::ui::{self, Colors, Shades as _, Tone, button};
use a206_core::app::{self, AppRequest, AppRequestState, Settle};
use a206_core::folders::{FolderAnswer, FolderLifetime, FolderRequest};
use a206_core::prompts::{AnswerError, PromptAnswer, UserPrompt};
use a206_core::{ApprovalDecision, ApprovalRequest, Command, Id, Thread};
use future_css_gpui::IconName;
use future_css_gpui::components::{Button, ButtonSize, ButtonVariant, Icon, IconSize};
use gpui_kit::component::Disableable;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Div, Entity, FontWeight, SharedString, Window, div, px, relative,
};
use std::collections::{HashMap, HashSet};

const HOUR: u64 = 60 * 60;

/// The requests of `thread` nobody settled yet.
pub fn open_app_requests(thread: &Thread) -> impl Iterator<Item = &AppRequest> {
    thread
        .app_requests
        .iter()
        .filter(|request| request.state == AppRequestState::Open)
}

/// What the user wrote, as an answer to a question.
fn in_words(written: impl AsRef<str>) -> PromptAnswer {
    PromptAnswer::Text {
        text: written.as_ref().trim().to_owned(),
    }
}

/// How many separate things `thread` waits on the user for.
pub fn count(thread: &Thread) -> usize {
    thread.approvals.len()
        + thread.prompts.len()
        + thread.folder_requests.len()
        + open_app_requests(thread).count()
}

/// The cards of one conversation.
pub struct Waiting {
    thread: Id,
    shell: Shell,
    /// Answers being written in the user's own words, by question.
    words: HashMap<Id, Entity<TextareaState>>,
    /// Answers on their way. Each is given once: its card stays disabled
    /// until the gateway takes it off the conversation, or refuses it.
    sending: HashSet<Id>,
    /// Folder requests to write that the user narrows to reading.
    read_only: HashSet<Id>,
    /// Changes about to be applied, waiting for a second click.
    confirming: HashSet<Id>,
}

impl Waiting {
    pub fn new(thread: Id, shell: Shell, cx: &mut Context<Self>) -> Self {
        cx.observe(&shell.gateway, |this, _, cx| {
            this.forget_settled(cx);
            cx.notify();
        })
        .detach();
        Self {
            thread,
            shell,
            words: HashMap::new(),
            sending: HashSet::new(),
            read_only: HashSet::new(),
            confirming: HashSet::new(),
        }
    }

    /// Drop what the window kept for requests that are gone.
    fn forget_settled(&mut self, cx: &App) {
        let snapshot = &self.shell.gateway.read(cx).snapshot;
        let open: HashSet<Id> = snapshot
            .thread(self.thread)
            .map(|thread| {
                let approvals = thread.approvals.iter().map(|a| a.id);
                let prompts = thread.prompts.iter().map(|p| p.id);
                let folders = thread.folder_requests.iter().map(|f| f.id);
                let changes = open_app_requests(thread).map(|r| r.id);
                approvals
                    .chain(prompts)
                    .chain(folders)
                    .chain(changes)
                    .collect()
            })
            .unwrap_or_default();
        self.words.retain(|id, _| open.contains(id));
        self.sending.retain(|id| open.contains(id));
        self.read_only.retain(|id| open.contains(id));
        self.confirming.retain(|id| open.contains(id));
    }

    /// Send the answer to `request`, once.
    fn answer(
        &mut self,
        request: Id,
        doing: &'static str,
        command: Command,
        cx: &mut Context<Self>,
    ) {
        if !self.sending.insert(request) {
            return;
        }
        let this = cx.entity().downgrade();
        self.shell.gateway.update(cx, |gateway, cx| {
            gateway.call(doing, command, cx, move |_, result, cx| {
                if result.is_err() {
                    // The window's banner says why; the user can try again.
                    this.update(cx, |this, cx| {
                        this.sending.remove(&request);
                        this.confirming.remove(&request);
                        cx.notify();
                    })
                    .ok();
                }
            });
        });
        cx.notify();
    }

    fn decide(
        &mut self,
        approval: &ApprovalRequest,
        decision: ApprovalDecision,
        cx: &mut Context<Self>,
    ) {
        let command = Command::ResolveApproval {
            thread: self.thread,
            approval: approval.id,
            digest: approval.digest.clone(),
            decision,
        };
        self.answer(approval.id, "Answering the approval", command, cx);
    }

    fn reply(&mut self, prompt: Id, answer: PromptAnswer, cx: &mut Context<Self>) {
        let command = Command::AnswerPrompt {
            thread: self.thread,
            prompt,
            answer,
        };
        self.answer(prompt, "Answering the question", command, cx);
    }

    /// Send what the user wrote, when the question accepts it.
    fn reply_in_words(&mut self, prompt: Id, cx: &mut Context<Self>) {
        let Some(words) = self.words.get(&prompt) else {
            return;
        };
        let answer = in_words(words.read(cx).value());
        let accepted = self
            .shell
            .gateway
            .read(cx)
            .snapshot
            .thread(self.thread)
            .and_then(|thread| thread.prompts.iter().find(|p| p.id == prompt))
            .is_some_and(|question| question.check(&answer).is_ok());
        if accepted {
            self.reply(prompt, answer, cx);
        }
    }

    fn grant(&mut self, request: &FolderRequest, lifetime: FolderLifetime, cx: &mut Context<Self>) {
        let answer = FolderAnswer::Grant {
            write: request.write && !self.read_only.contains(&request.id),
            lifetime,
        };
        self.answer_folder(request.id, answer, cx);
    }

    fn answer_folder(&mut self, request: Id, answer: FolderAnswer, cx: &mut Context<Self>) {
        let command = Command::AnswerFolderRequest {
            thread: self.thread,
            request,
            answer,
        };
        self.answer(request, "Answering the folder request", command, cx);
    }

    fn settle(&mut self, request: Id, settle: Settle, cx: &mut Context<Self>) {
        let command = Command::SettleAppRequest {
            thread: self.thread,
            request,
            settle,
        };
        self.answer(request, "Answering the change request", command, cx);
    }

    /// The field for an answer to `prompt` in the user's own words.
    fn field(
        &mut self,
        prompt: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TextareaState> {
        if let Some(field) = self.words.get(&prompt) {
            return field.clone();
        }
        let field = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 6)
                .submit_on_enter(true)
        });
        cx.subscribe(&field, move |this, _, event: &InputEvent, cx| match event {
            InputEvent::PressEnter { shift: false, .. } => this.reply_in_words(prompt, cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        })
        .detach();
        self.words.insert(prompt, field.clone());
        field
    }

    fn approval(&self, approval: ApprovalRequest, cx: &mut Context<Self>) -> AnyElement {
        let idle = !self.sending.contains(&approval.id);
        let uses = approval
            .capabilities
            .iter()
            .map(|capability| capability.label())
            .collect::<Vec<_>>()
            .join(", ");
        let arguments = exactly(approval.id, approval.arguments.clone(), cx);
        let allowed = approval.clone();
        let denied = approval.clone();
        card(
            approval.id,
            IconName::Warning,
            Tone::Warning,
            format!("Allow {} to run once?", approval.tool),
            cx,
        )
        .when(!uses.is_empty(), |body| {
            body.child(small(format!("Uses: {uses}"), cx))
        })
        .child(small("With exactly these arguments:", cx))
        .child(arguments)
        .child(
            actions()
                .child(button(
                    approval.id,
                    "Allow once",
                    ButtonVariant::Primary,
                    idle,
                    cx.listener(move |this, _, _, cx| {
                        this.decide(&allowed, ApprovalDecision::Approve, cx);
                    }),
                ))
                .child(button(
                    approval.id,
                    "Deny",
                    ButtonVariant::Secondary,
                    idle,
                    cx.listener(move |this, _, _, cx| {
                        this.decide(&denied, ApprovalDecision::Deny, cx);
                    }),
                )),
        )
        .finish()
    }

    fn question(
        &mut self,
        question: UserPrompt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = question.id;
        let idle = !self.sending.contains(&id);
        let field = question.other.then(|| self.field(id, window, cx));
        let checked = field.as_ref().map_or(Err(AnswerError::Empty), |field| {
            question.check(&in_words(field.read(cx).value()))
        });
        let acceptable = checked.is_ok();
        // An empty field needs no reason beside it.
        let refusal = checked.err().filter(|error| *error != AnswerError::Empty);
        let mut choices = actions();
        for (index, choice) in question.choices.iter().enumerate() {
            let Ok(index) = u32::try_from(index) else {
                continue;
            };
            choices = choices.child(
                Button::new(
                    SharedString::from(format!("choice-{id}-{index}")),
                    choice.clone(),
                )
                .variant(ButtonVariant::Secondary)
                .size(ButtonSize::Sm)
                .disabled(!idle)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.reply(id, PromptAnswer::Choice { index }, cx);
                })),
            );
        }
        let mut choices = (!question.choices.is_empty()).then_some(choices);
        let label = if question.choices.is_empty() {
            "Your answer"
        } else {
            "Or answer in your own words"
        };
        card(
            id,
            IconName::Help,
            Tone::Info,
            question.question.clone(),
            cx,
        )
        .when(field.is_some() && !question.choices.is_empty(), |body| {
            body.child(choices.take().unwrap_or_else(actions))
        })
        .when_some(field, |body, field| {
            body.child(small(label, cx)).child(
                ui::sends_on_enter()
                    .debug_selector(|| "answer-field".to_owned())
                    .child(Textarea::new(&field).aria_label(label).disabled(!idle)),
            )
        })
        .when_some(refusal, |body, refusal| {
            let c = Colors::of(cx);
            body.child(
                div()
                    .debug_selector(|| "answer-refusal".to_owned())
                    .text_xs()
                    .text_color(c.danger_text)
                    .child(format!("Not sent yet: {refusal}.")),
            )
        })
        .child(
            // Without a field, Decline stands beside the suggestions.
            choices
                .take()
                .unwrap_or_else(actions)
                .when(question.other, |row| {
                    row.child(button(
                        id,
                        "Send answer",
                        ButtonVariant::Primary,
                        idle && acceptable,
                        cx.listener(move |this, _, _, cx| this.reply_in_words(id, cx)),
                    ))
                })
                .child(button(
                    id,
                    "Decline",
                    ButtonVariant::Ghost,
                    idle,
                    cx.listener(move |this, _, _, cx| this.reply(id, PromptAnswer::Decline, cx)),
                )),
        )
        .finish()
    }

    fn folder(&self, request: FolderRequest, cx: &mut Context<Self>) -> AnyElement {
        let id = request.id;
        let idle = !self.sending.contains(&id);
        let read_only = self.read_only.contains(&id);
        let grant = |label: &'static str, lifetime, variant, cx: &mut Context<Self>| {
            let request = request.clone();
            button(
                id,
                label,
                variant,
                idle,
                cx.listener(move |this, _, _, cx| this.grant(&request, lifetime, cx)),
            )
        };
        let conversation = grant(
            "Allow in this conversation",
            FolderLifetime::Conversation,
            ButtonVariant::Primary,
            cx,
        );
        let hour = grant(
            "Allow for 1 hour",
            FolderLifetime::For { seconds: HOUR },
            ButtonVariant::Secondary,
            cx,
        );
        // A helper holds only what was granted to it, so the gateway refuses
        // to grant it a folder for good.
        let always = (!request.helper).then(|| {
            grant(
                "Always allow",
                FolderLifetime::Always,
                ButtonVariant::Secondary,
                cx,
            )
        });
        let reach = match &request.agent {
            _ if request.helper => None,
            Some(agent) => Some(format!("Always allow reaches the agent {agent}.")),
            None => Some("Always allow reaches all your conversations.".to_owned()),
        };
        card(
            id,
            IconName::Folder,
            Tone::Warning,
            format!(
                "{} {}?",
                if request.write {
                    "Read and change files in"
                } else {
                    "Read files in"
                },
                request.path.display()
            ),
            cx,
        )
        .when(!request.reason.is_empty(), |body| {
            body.child(small(format!("Its reason: {}", request.reason), cx))
        })
        .children(reach.map(|reach| small(reach, cx)))
        .when(request.write, |body| {
            body.child(
                div()
                    .debug_selector(|| "Allow reading only".to_owned())
                    .child(
                        Checkbox::new(SharedString::from(format!("read-only-{id}")))
                            .label("Allow reading only")
                            .checked(read_only)
                            .disabled(!idle)
                            .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                if *checked {
                                    this.read_only.insert(id);
                                } else {
                                    this.read_only.remove(&id);
                                }
                                cx.notify();
                            })),
                    ),
            )
        })
        .child(
            actions()
                .child(conversation)
                .child(hour)
                .children(always)
                .child(button(
                    id,
                    "Deny",
                    ButtonVariant::Ghost,
                    idle,
                    cx.listener(move |this, _, _, cx| {
                        this.answer_folder(id, FolderAnswer::Deny, cx);
                    }),
                )),
        )
        .finish()
    }

    fn change(&self, request: AppRequest, cx: &mut Context<Self>) -> AnyElement {
        let id = request.id;
        let idle = !self.sending.contains(&id);
        let confirming = self.confirming.contains(&id);
        let asked = request.request;
        let place = app::Place::parse(&asked.place);
        let label = place.map_or_else(|| asked.place.clone(), |place| place.label().to_owned());
        let page = place
            .map(|place| (place, asked.id.clone()))
            .filter(|(place, at)| Shell::can_show(*place, at.as_deref()));
        let applies = asked.applies();
        let settings = &self.shell.gateway.read(cx).snapshot.settings;
        // Shown whole, so nothing in a value the user may apply is hidden.
        let values: Vec<(&'static str, String)> = asked
            .proposed()
            .into_iter()
            .map(|(setting, value)| {
                (
                    setting.label(),
                    format!("{} → {}", shown(&setting.read(settings)), shown(&value)),
                )
            })
            .collect();
        let mut row = actions();
        if confirming {
            row = row
                .child(button(
                    id,
                    "Apply now",
                    ButtonVariant::Primary,
                    idle,
                    cx.listener(move |this, _, _, cx| this.settle(id, Settle::Apply, cx)),
                ))
                .child(button(
                    id,
                    "Cancel",
                    ButtonVariant::Ghost,
                    idle,
                    cx.listener(move |this, _, _, cx| {
                        this.confirming.remove(&id);
                        cx.notify();
                    }),
                ));
        } else {
            row = row
                .when(applies, |row| {
                    row.child(button(
                        id,
                        "Apply these values",
                        ButtonVariant::Primary,
                        idle,
                        cx.listener(move |this, _, _, cx| {
                            this.confirming.insert(id);
                            cx.notify();
                        }),
                    ))
                })
                .when_some(page, |row, (place, at)| {
                    let open = format!("Open {}", place.label());
                    row.child(button(
                        id,
                        open,
                        if applies {
                            ButtonVariant::Secondary
                        } else {
                            ButtonVariant::Primary
                        },
                        true,
                        cx.listener(move |this, _, window, cx| {
                            this.shell.show(place, at.as_deref(), window, cx);
                        }),
                    ))
                })
                .child(button(
                    id,
                    "Mark done",
                    ButtonVariant::Secondary,
                    idle,
                    cx.listener(move |this, _, _, cx| this.settle(id, Settle::Done, cx)),
                ))
                .child(button(
                    id,
                    "Dismiss",
                    ButtonVariant::Ghost,
                    idle,
                    cx.listener(move |this, _, _, cx| this.settle(id, Settle::Dismiss, cx)),
                ));
        }
        card(
            id,
            IconName::Settings,
            Tone::Accent,
            format!("Change {label}?"),
            cx,
        )
        .child(small(asked.why.clone(), cx))
        .children(
            values
                .into_iter()
                .map(|(label, value)| ui::field_row(label, SharedString::from(value), cx)),
        )
        .children(asked.details.map(|details| small(details, cx)))
        .when(place.is_some_and(app::Place::user_only), |body| {
            body.child(small("Only you can change this.", cx))
        })
        .when(!applies, |body| {
            let words = "Make this change yourself, then mark it done.";
            body.child(small(words, cx))
        })
        .when(confirming, |body| {
            body.child(small("Apply over the current values?", cx))
        })
        .child(row)
        .finish()
    }
}

impl Render for Waiting {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let snapshot = self.shell.gateway.read(cx).snapshot.clone();
        let mut column = div().flex().flex_col().gap_2();
        let Some(thread) = snapshot.thread(self.thread) else {
            return column;
        };
        for approval in &thread.approvals {
            column = column.child(self.approval(approval.clone(), cx));
        }
        for question in &thread.prompts {
            column = column.child(self.question(question.clone(), window, cx));
        }
        for request in &thread.folder_requests {
            column = column.child(self.folder(request.clone(), cx));
        }
        for request in open_app_requests(thread) {
            column = column.child(self.change(request.clone(), cx));
        }
        column
    }
}

/// One open `app_request` targeting a page or Settings section, with the
/// conversation that originated it (APP-031/032).
#[derive(Clone, Debug, PartialEq)]
pub struct AskedRequest {
    pub thread: Id,
    pub title: String,
    pub request: AppRequest,
}

/// Open `app_requests` matching any `(place, target_id)` pair, deduplicated
/// by request ID and sorted oldest first.
pub fn open_requests_at_any(
    snapshot: &a206_core::Snapshot,
    targets: &[(app::Place, Option<String>)],
) -> Vec<AskedRequest> {
    let mut seen = HashSet::new();
    let mut asked: Vec<AskedRequest> = Vec::new();
    for thread in &snapshot.threads {
        for req in open_app_requests(thread) {
            let matched = targets.iter().any(|(place, target_id)| {
                req.request.place == place.name()
                    && (req.request.id.is_none() || req.request.id == *target_id)
            });
            if matched && seen.insert(req.id) {
                asked.push(AskedRequest {
                    thread: thread.id,
                    title: thread.title.clone(),
                    request: req.clone(),
                });
            }
        }
    }
    asked.sort_by_key(|item| item.request.at);
    asked
}

/// Open `app_requests` shown directly on the page or Settings section they
/// target, with two-step Apply confirmation, Mark done, and Dismiss.
pub struct RequestsAt {
    shell: Shell,
    targets: Vec<(app::Place, Option<String>)>,
    sending: HashSet<Id>,
    confirming: HashSet<Id>,
}

impl RequestsAt {
    pub fn new(shell: Shell, place: Option<app::Place>, cx: &mut Context<Self>) -> Self {
        cx.observe(&shell.gateway, |this, _, cx| {
            this.forget_settled(cx);
            cx.notify();
        })
        .detach();
        Self {
            shell,
            targets: place.into_iter().map(|p| (p, None)).collect(),
            sending: HashSet::new(),
            confirming: HashSet::new(),
        }
    }

    pub fn set_target(
        &mut self,
        place: Option<app::Place>,
        target_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let next = place.map(|p| vec![(p, target_id)]).unwrap_or_default();
        self.set_targets(next, cx);
    }

    pub fn set_targets(
        &mut self,
        targets: Vec<(app::Place, Option<String>)>,
        cx: &mut Context<Self>,
    ) {
        if self.targets != targets {
            self.targets = targets;
            cx.notify();
        }
    }

    fn forget_settled(&mut self, cx: &App) {
        let open: HashSet<Id> = self
            .shell
            .gateway
            .read(cx)
            .snapshot
            .threads
            .iter()
            .flat_map(open_app_requests)
            .map(|r| r.id)
            .collect();
        self.sending.retain(|id| open.contains(id));
        self.confirming.retain(|id| open.contains(id));
    }

    fn settle(&mut self, thread: Id, request: Id, settle: Settle, cx: &mut Context<Self>) {
        if !self.sending.insert(request) {
            return;
        }
        let this = cx.entity().downgrade();
        self.shell.gateway.update(cx, |gateway, cx| {
            gateway.call(
                "Answering the change request",
                Command::SettleAppRequest {
                    thread,
                    request,
                    settle,
                },
                cx,
                move |_, result, cx| {
                    if result.is_err() {
                        this.update(cx, |this, cx| {
                            this.sending.remove(&request);
                            this.confirming.remove(&request);
                            cx.notify();
                        })
                        .ok();
                    }
                },
            );
        });
        cx.notify();
    }
}

impl Render for RequestsAt {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.targets.is_empty() {
            return div().into_any_element();
        }
        let snapshot = self.shell.gateway.read(cx).snapshot.clone();
        let asked = open_requests_at_any(&snapshot, &self.targets);
        if asked.is_empty() {
            return div().into_any_element();
        }
        let mut column = div().flex().flex_col().gap_2();
        for item in asked {
            let thread_id = item.thread;
            let req_id = item.request.id;
            let idle = !self.sending.contains(&req_id);
            let confirming = self.confirming.contains(&req_id);
            let asked_req = item.request.request;
            let place = app::Place::parse(&asked_req.place);
            let label = place.map_or_else(|| asked_req.place.clone(), |p| p.label().to_owned());
            let user_only = place.is_some_and(app::Place::user_only);
            let applies = asked_req.applies();
            let values: Vec<(&'static str, String)> = asked_req
                .proposed()
                .into_iter()
                .map(|(setting, value)| {
                    (
                        setting.label(),
                        format!(
                            "{} → {}",
                            shown(&setting.read(&snapshot.settings)),
                            shown(&value)
                        ),
                    )
                })
                .collect();
            let mut row = actions();
            if confirming {
                row = row
                    .child(button(
                        req_id,
                        "Apply now",
                        ButtonVariant::Primary,
                        idle,
                        cx.listener(move |this, _, _, cx| {
                            this.settle(thread_id, req_id, Settle::Apply, cx);
                        }),
                    ))
                    .child(button(
                        req_id,
                        "Cancel",
                        ButtonVariant::Ghost,
                        idle,
                        cx.listener(move |this, _, _, cx| {
                            this.confirming.remove(&req_id);
                            cx.notify();
                        }),
                    ));
            } else {
                row = row
                    .when(applies, |row| {
                        row.child(button(
                            req_id,
                            "Apply these values",
                            ButtonVariant::Primary,
                            idle,
                            cx.listener(move |this, _, _, cx| {
                                this.confirming.insert(req_id);
                                cx.notify();
                            }),
                        ))
                    })
                    .child(button(
                        req_id,
                        "Mark done",
                        ButtonVariant::Secondary,
                        idle,
                        cx.listener(move |this, _, _, cx| {
                            this.settle(thread_id, req_id, Settle::Done, cx);
                        }),
                    ))
                    .child(button(
                        req_id,
                        "Dismiss",
                        ButtonVariant::Ghost,
                        idle,
                        cx.listener(move |this, _, _, cx| {
                            this.settle(thread_id, req_id, Settle::Dismiss, cx);
                        }),
                    ))
                    .child(button(
                        req_id,
                        format!("From {}", item.title),
                        ButtonVariant::Ghost,
                        true,
                        cx.listener(move |this, _, window, cx| {
                            this.shell
                                .go(crate::places::Place::Chat(Some(thread_id)), window, cx);
                        }),
                    ));
            }
            let rendered = card(
                req_id,
                IconName::Settings,
                Tone::Accent,
                format!("An agent asks you to change {label}"),
                cx,
            )
            .child(small(asked_req.why, cx))
            .children(
                values
                    .into_iter()
                    .map(|(k, v)| ui::field_row(k, SharedString::from(v), cx)),
            )
            .children(asked_req.details.map(|details| small(details, cx)))
            .when(user_only, |body| {
                body.child(small("Only you can change this.", cx))
            })
            .when(!applies, |body| {
                body.child(small(
                    "Make this change yourself on this page, then mark it done.",
                    cx,
                ))
            })
            .when(confirming, |body| {
                body.child(small("Apply over the current values?", cx))
            })
            .child(row)
            .finish();
            column = column.child(rendered);
        }
        // Bound the request stack and scroll it independently so multiple
        // pending requests never push page controls out of reach.
        div()
            .id("requests-at")
            .flex_none()
            .max_h(relative(0.35))
            .overflow_y_scroll()
            .px_6()
            .pt_4()
            .child(column)
            .into_any_element()
    }
}

/// A value as the user reads it: text as it is, nothing as "none", the rest
/// as compact JSON.
fn shown(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Null => "none".to_owned(),
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// A card being filled: its icon and title are drawn, its body grows.
struct Card {
    frame: Div,
    body: Div,
}

fn card(id: Id, icon: IconName, tone: Tone, title: impl Into<SharedString>, cx: &App) -> Card {
    let c = Colors::of(cx);
    Card {
        frame: div()
            .flex()
            .gap_3()
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(tone.fill(&c))
            .bg(tone.subtle(&c))
            .text_color(c.text)
            .child(
                Icon::new(SharedString::from(format!("waiting-icon-{id}")), icon)
                    .size(IconSize::Md)
                    .color(tone.text(&c))
                    .decorative(),
            ),
        body: div()
            .flex()
            .flex_col()
            .gap_2()
            .flex_1()
            .min_w_0()
            .text_sm()
            .child(div().font_weight(FontWeight::SEMIBOLD).child(title.into())),
    }
}

impl Card {
    fn finish(self) -> AnyElement {
        self.frame.child(self.body).into_any_element()
    }
}

impl ParentElement for Card {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.body.extend(elements);
    }
}

impl FluentBuilder for Card {}

fn actions() -> Div {
    div().flex().flex_wrap().gap_2()
}

/// Secondary words in a card.
fn small(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_xs()
        .text_color(Colors::of(cx).text)
        .child(text.into())
}

/// The arguments an approval covers, whole: long ones scroll.
fn exactly(id: Id, arguments: String, cx: &App) -> impl IntoElement {
    let c = Colors::of(cx);
    div()
        .id(SharedString::from(format!("arguments-{id}")))
        .max_h(px(160.))
        .overflow_y_scroll()
        .p_2()
        .rounded_md()
        .bg(c.surface)
        .text_xs()
        .font_family(ui::mono(cx))
        .child(arguments)
}
