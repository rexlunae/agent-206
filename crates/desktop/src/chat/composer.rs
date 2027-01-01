//! The composer: one growing text field with its controls in a toolbar
//! beneath: attachments, model/provider, mode, approvals, reasoning effort,
//! context/grants/balance/cost/speed widgets, mode prompts, pause/resume/steer,
//! and send or stop.
mod offers;

use super::actions;
use super::timing::{self, Selected, balance_label, context_percent, short_tokens};
use crate::act::{Act, New};
use crate::models::pick::{ModelPick, Now, Picked};
use crate::pages::Shell;
use crate::settings::general;
use crate::ui::{self, Colors, Pressable as _, Tone};
use a206_core::slash::{self, Skills, Slash, Typed};
use a206_core::{
    ApprovalMode, CodingBackend, Command, ErrorKind, ErrorReport, Id, ImageAttachment, MAX_IMAGES,
    Mode, ModelKey, PathKind, PathSuggestion, Reply, RunState, Snapshot, TextAttachment, Thread,
};
use future_css_gpui::components::{ButtonSize, ButtonVariant, Icon, IconButton, IconSize};
use future_css_gpui::{ActiveTheme, IconName, Token};
use gpui_kit::component::Sizable;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::prelude::*;
use gpui_kit::{
    Anchor, App, BoxShadow, ClickEvent, Context, Entity, FocusHandle, Focusable, KeyDownEvent,
    PathPromptOptions, Pixels, ScrollHandle, SharedString, Window, div, point, px,
};

use offers::Offers;

/// The most text a message takes, attachments included.
pub const TEXT_ATTACHMENT_LIMIT: usize = 128 * 1024;
const MAX_TEXT_ATTACHMENTS: usize = 8;

/// Whether `thread` is an active Native run accepting follow-up steers
/// (never during manual compaction, which never opens a steering queue).
fn can_steer(thread: &Thread) -> bool {
    thread.state == RunState::Running
        && thread.backend == CodingBackend::Native
        && thread.compacting.is_none()
}

/// A message that was not sent yet.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Draft {
    pub text: String,
    attachments: Vec<TextAttachment>,
    images: Vec<ImageAttachment>,
}

pub struct Composer {
    thread: Id,
    shell: Shell,
    pub text: Entity<TextareaState>,
    pick: Entity<ModelPick>,
    attachments: Vec<TextAttachment>,
    images: Vec<ImageAttachment>,
    attachment_errors: Vec<ErrorReport>,
    attachment_errors_scroll: ScrollHandle,
    attachment_errors_focus: FocusHandle,
    /// Number of in-flight attachment reads or image uploads; blocks Send and
    /// concurrent attach batches until every selected file finishes staging.
    staging_attachments: usize,
    /// What can finish what is written.
    offers: Offers,
    /// Why the command written cannot run.
    refused: Option<ErrorReport>,
}

impl Composer {
    pub fn new(thread: Id, shell: Shell, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let gateway = shell.gateway.clone();
        let text = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 12)
                .submit_on_enter(true)
                .placeholder("Message, / for commands, @ for files")
        });
        cx.subscribe_in(
            &text,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { shift: false, .. } => this.submit(window, cx),
                InputEvent::Change => this.written(cx),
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
            this.picked(picked, None, window, cx);
        })
        .detach();
        let mut composer = Self {
            thread,
            shell,
            text,
            pick,
            attachments: Vec::new(),
            images: Vec::new(),
            attachment_errors: Vec::new(),
            attachment_errors_scroll: ScrollHandle::new(),
            attachment_errors_focus: cx.focus_handle(),
            staging_attachments: 0,
            offers: Offers::default(),
            refused: None,
        };
        composer.follow(window, cx);
        composer
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.text.read(cx).focus_handle(cx).focus(window, cx);
    }

    /// What is written and not sent.
    pub fn draft(&self, cx: &App) -> Option<Draft> {
        let draft = Draft {
            text: self.text.read(cx).value().to_string(),
            attachments: self.attachments.clone(),
            images: self.images.clone(),
        };
        let empty =
            draft.text.is_empty() && draft.attachments.is_empty() && draft.images.is_empty();
        (!empty).then_some(draft)
    }

    /// Put `draft` back.
    pub fn write(&mut self, draft: Draft, window: &mut Window, cx: &mut Context<Self>) {
        self.text
            .update(cx, |text, cx| ui::write(text, draft.text, window, cx));
        self.attachments = draft.attachments;
        self.images = draft.images;
        self.check_images(cx);
        cx.notify();
    }

    /// Take off the images the gateway no longer holds and say which: it
    /// keeps an image that no message refers to only until it restarts, and
    /// refuses a message that names one it lost.
    fn check_images(&self, cx: &mut Context<Self>) {
        let gateway = self.shell.gateway.clone();
        for image in self.images.clone() {
            let gateway = gateway.clone();
            cx.spawn(async move |this, cx| {
                let line = gateway.read_with(cx, |gateway, _| gateway.line());
                let digest = image.digest.clone();
                let answer = line.ask(Command::ReadImage { digest }).await;
                if !matches!(&answer, Err(report) if report.kind == ErrorKind::NotFound) {
                    return;
                }
                this.update(cx, |composer, cx| {
                    let before = composer.images.len();
                    composer.images.retain(|kept| kept.digest != image.digest);
                    if composer.images.len() < before {
                        composer.attachment_errors.push(ErrorReport::new(
                            ErrorKind::NotFound,
                            format!("{} is no longer stored. Attach it again.", image.name),
                        ));
                        cx.notify();
                    }
                })
                .ok();
            })
            .detach();
        }
    }

    /// Whether the provider shown is the one that answers, and not one that
    /// waits for one of its models to be chosen.
    pub fn settled(&self, cx: &App) -> bool {
        self.pick.read(cx).settled()
    }

    /// Whether the conversation takes a message now; a draft waits here
    /// otherwise.
    fn can_send(&self, cx: &App) -> bool {
        let gateway = self.shell.gateway.read(cx);
        gateway.ready()
            && self.staging_attachments == 0
            // Not to a provider that is no longer the one shown.
            && self.settled(cx)
            && gateway
                .snapshot
                .thread(self.thread)
                .is_some_and(|t| has_a_model(t) && !t.state.is_active())
    }

    /// Do what is written: run a command, or send a message to the
    /// conversation or to the response that runs in it.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let draft = self.text.read(cx).value().trim_end().to_owned();
        let gateway = self.shell.gateway.read(cx);
        let Some(thread) = gateway.snapshot.thread(self.thread) else {
            return;
        };
        let steers = can_steer(thread);
        let skills = self.offers.skills(thread, &gateway.snapshot);
        let refused = match slash::parse(&draft, &skills) {
            Ok(Typed::Send(text)) if steers => return self.steer(text, draft, window, cx),
            Ok(Typed::Send(text)) => return self.send(text, draft, window, cx),
            Ok(Typed::Run(slash)) => self.run(slash, draft, window, cx).err(),
            Err(report) => Some(report),
        };
        self.refused = refused;
        cx.notify();
    }

    /// Run `slash`, which `draft` holds, as the control that does the same.
    fn run(
        &mut self,
        slash: Slash,
        draft: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), ErrorReport> {
        let shell = self.shell.clone();
        let gateway = shell.gateway.read(cx);
        let refused = |why| Err(ErrorReport::new(ErrorKind::InvalidRequest, why));
        let Some(thread) = gateway.snapshot.thread(self.thread) else {
            return refused("This conversation is no longer available");
        };
        if !gateway.ready() {
            return refused("The gateway is not connected");
        }
        if let Slash::Attach(path) = slash {
            if thread.state.is_active() || self.staging_attachments > 0 {
                return refused("Files are attached once nothing runs here");
            }
            self.attach_named(path, draft, String::new(), window, cx);
            return Ok(());
        }
        let command = slash::resolve(slash.clone(), thread, &gateway.snapshot, true)?;
        self.text
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.written(cx);
        match (slash, command) {
            (Slash::New, _) => shell.act(Act::New(New::Chat), window, cx),
            (Slash::Fork, _) => actions::fork(&shell, self.thread, None, window, cx),
            // Whatever answered before gives way to the model.
            (
                Slash::Model(_),
                Command::ConfigureThread {
                    model: Some(model), ..
                },
            ) => self.picked(&Picked::Model(model), Some(draft), window, cx),
            (_, command) => {
                let refused = self.give_back(draft, window, cx);
                shell.gateway.update(cx, |gateway, cx| {
                    gateway.call("Running the command", command, cx, |_, result, cx| {
                        if result.is_err() {
                            refused(cx);
                        }
                    });
                });
            }
        }
        Ok(())
    }

    /// What puts `draft` back once the gateway refused it, before whatever
    /// was written since.
    fn give_back(
        &self,
        draft: String,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl FnOnce(&mut App) + 'static {
        let (this, handle) = (cx.weak_entity(), window.window_handle());
        move |cx| {
            // Once the gateway is free: what is written may be offered more.
            cx.defer(move |cx| {
                handle
                    .update(cx, |_, window, cx| {
                        this.update(cx, |composer, cx| {
                            let since = composer.text.read(cx).value();
                            let words = if since.is_empty() {
                                draft
                            } else {
                                format!("{draft}\n{since}")
                            };
                            // It was not typed now, so it asks for no paths.
                            composer
                                .text
                                .update(cx, |state, cx| ui::write(state, words, window, cx));
                            cx.notify();
                        })
                        .ok();
                    })
                    .ok();
            });
        }
    }

    /// Send `text`, as written elsewhere for a conversation that was just
    /// made. What is not sent is in the box.
    pub fn say(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let draft = Draft {
            text: text.clone(),
            ..Draft::default()
        };
        self.write(draft, window, cx);
        self.send_now(text.clone(), text, window, cx);
    }

    /// Send `text`, which was written as `draft`, if the conversation takes
    /// a message now.
    fn send(&mut self, text: String, draft: String, window: &mut Window, cx: &mut Context<Self>) {
        let nothing =
            text.trim().is_empty() && self.attachments.is_empty() && self.images.is_empty();
        if !nothing && self.can_send(cx) {
            self.send_now(text, draft, window, cx);
        }
    }

    fn send_now(
        &mut self,
        text: String,
        draft: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let total_bytes = text.len() + self.attachments.iter().map(|a| a.text.len()).sum::<usize>();
        if total_bytes > TEXT_ATTACHMENT_LIMIT {
            self.attachment_errors = vec![ErrorReport::new(
                ErrorKind::InvalidRequest,
                "Message and attachments exceed 128 KiB.",
            )];
            cx.notify();
            return;
        }
        if self.attachments.len() > MAX_TEXT_ATTACHMENTS {
            self.attachment_errors = vec![ErrorReport::new(
                ErrorKind::InvalidRequest,
                "Attach at most eight text documents.",
            )];
            cx.notify();
            return;
        }
        self.attachment_errors.clear();
        self.text
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.written(cx);
        let staged = std::mem::take(&mut self.attachments);
        let staged_images = std::mem::take(&mut self.images);
        let thread = self.thread;
        let this = cx.entity().downgrade();
        let refused = self.give_back(draft, window, cx);
        self.shell.gateway.update(cx, |gateway, cx| {
            gateway.call(
                "Sending the message",
                Command::Send {
                    thread,
                    text,
                    attachments: staged.clone(),
                    images: staged_images.clone(),
                },
                cx,
                move |_, result, cx| {
                    if result.is_err() {
                        // Nothing was sent: give the words and attachments back.
                        refused(cx);
                        this.update(cx, |composer, cx| {
                            if composer.attachments.is_empty() {
                                composer.attachments = staged;
                            }
                            if composer.images.is_empty() {
                                composer.images = staged_images;
                            }
                            composer.check_images(cx);
                            cx.notify();
                        })
                        .ok();
                    }
                },
            );
        });
    }

    /// Add `text`, which was written as `draft`, to the response that runs.
    fn steer(&mut self, text: String, draft: String, window: &mut Window, cx: &mut Context<Self>) {
        let text = text.trim().to_owned();
        if text.is_empty() || !self.shell.gateway.read(cx).ready() {
            return;
        }
        self.text
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.written(cx);
        let steer = Command::Steer {
            thread: self.thread,
            text,
        };
        let refused = self.give_back(draft, window, cx);
        self.shell.gateway.update(cx, |gateway, cx| {
            gateway.call("Steering the run", steer, cx, |_, result, cx| {
                if result.is_err() {
                    refused(cx);
                }
            });
        });
    }

    /// Stage local files selected from the desktop picker.
    ///
    /// When the gateway runs on this computer (`gateway.local`), paths are sent
    /// to `Command::AttachPaths` so the gateway reads them off the UI thread
    /// with its project and credential-path rules. When the gateway runs on
    /// another host over SSH, picked desktop files are read locally off the UI
    /// thread through `a206_runtime::attach` (bounded I/O, credential-path
    /// protection, NUL rejection, and secret redaction), and images are staged
    /// on the remote gateway via `Command::StageImage`.
    fn attach_files(&mut self, cx: &mut Context<Self>) {
        let mixed = cx.can_select_mixed_files_and_dirs();
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: mixed,
            multiple: true,
            prompt: Some(
                if mixed {
                    "Attach files or folders"
                } else {
                    "Attach files"
                }
                .into(),
            ),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let path_strings: Vec<String> = paths
                .into_iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            if path_strings.is_empty() {
                return;
            }
            this.update(cx, |composer, cx| {
                composer.stage_paths(path_strings, false, None, cx);
            })
            .ok();
        })
        .detach();
    }

    fn attach_folders(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some("Attach folders".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let path_strings: Vec<String> = paths
                .into_iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            if path_strings.is_empty() {
                return;
            }
            this.update(cx, |composer, cx| {
                composer.stage_paths(path_strings, false, None, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Stage one or more paths selected from the desktop picker (`gateway_paths
    /// == false`) or `@path` workspace completion (`gateway_paths == true`).
    /// Paths returned by `Command::SuggestPaths` belong to the gateway's
    /// workspace and must always be read by the gateway via `AttachPaths`.
    /// When `restore_draft` is `Some((window, expected_after_strip, original))`,
    /// a rejected or empty `@path` attachment restores `original` without
    /// overwriting newer user edits.
    fn stage_paths(
        &mut self,
        path_strings: Vec<String>,
        gateway_paths: bool,
        restore_draft: Option<(gpui_kit::AnyWindowHandle, String, String)>,
        cx: &mut Context<Self>,
    ) {
        if path_strings.is_empty() {
            return;
        }
        self.staging_attachments = self.staging_attachments.saturating_add(1);
        self.attachment_errors.clear();
        self.attachment_errors_scroll
            .set_offset(point(px(0.), px(0.)));
        let used: usize = self.attachments.iter().map(|a| a.text.len()).sum();
        let draft_len = self.text.read(cx).value().len();
        let room = TEXT_ATTACHMENT_LIMIT.saturating_sub(used.saturating_add(draft_len));
        cx.notify();

        let thread = self.thread;
        let gateway = self.shell.gateway.clone();
        let (local, local_root, image_input) = {
            let gw = gateway.read(cx);
            let image_input = gw.snapshot.thread(thread).and_then(|t| {
                if t.backend == CodingBackend::Acp {
                    None
                } else {
                    Selected::of(&gw.snapshot, t)
                        .model
                        .and_then(|m| m.image_input)
                }
            });
            (gw.local, gw.local_root.clone(), image_input)
        };
        let this_cb = cx.entity().downgrade();
        let text_entity = self.text.clone();
        if local || gateway_paths {
            gateway.update(cx, |gw, cx| {
                gw.call(
                    "Attaching files",
                    Command::AttachPaths {
                        thread,
                        paths: path_strings,
                        room: u32::try_from(room).unwrap_or(u32::MAX),
                    },
                    cx,
                    move |_, result, cx| {
                        let mut accepted = false;
                        this_cb
                            .update(cx, |composer, cx| {
                                composer.staging_attachments =
                                    composer.staging_attachments.saturating_sub(1);
                                let before_texts = composer.attachments.len();
                                let before_images = composer.images.len();
                                match result {
                                    Ok(Reply::AttachedPaths(read)) => {
                                        composer.apply_attached_paths(read, image_input);
                                        accepted = composer.attachments.len() > before_texts
                                            || composer.images.len() > before_images;
                                    }
                                    Ok(_) => {
                                        composer.attachment_errors.push(ErrorReport::new(
                                            ErrorKind::Protocol,
                                            "Unexpected response to attached paths.",
                                        ));
                                    }
                                    Err(report) => {
                                        composer.attachment_errors.push(report);
                                    }
                                }
                                cx.notify();
                            })
                            .ok();
                        if !accepted && let Some((handle, expected, original)) = restore_draft {
                            handle
                                .update(cx, |_, window, cx| {
                                    text_entity.update(cx, |state, cx| {
                                        if state.value() == expected {
                                            ui::write(state, original, window, cx);
                                        }
                                    });
                                })
                                .ok();
                        }
                    },
                );
            });
            return;
        }

        // Remote SSH gateway: read desktop-picked files on this computer off
        // the UI thread with the same bounded, credential-protecting reader,
        // then stage any images via `Command::StageImage`.
        cx.spawn(async move |this, cx| {
            let local_read = cx
                .background_executor()
                .spawn(async move {
                    let rules = a206_runtime::attach::local_rules(local_root);
                    read_local_attachments(&path_strings, &rules, room)
                })
                .await;

            let images_to_stage = this
                .update(cx, |composer, cx| {
                    let to_stage = stage_text_and_filter_images(
                        &mut composer.attachments,
                        composer.images.len(),
                        local_read.texts,
                        local_read.images,
                        local_read.errors,
                        image_input,
                    );
                    composer.attachment_errors = to_stage.errors;
                    composer.staging_attachments = composer
                        .staging_attachments
                        .saturating_add(to_stage.images.len())
                        .saturating_sub(1);
                    cx.notify();
                    to_stage.images
                })
                .unwrap_or_default();

            for (name, data) in images_to_stage {
                let this_img = this.clone();
                gateway.update(cx, |gw, cx| {
                    gw.call(
                        "Staging image",
                        Command::StageImage { name, data },
                        cx,
                        move |_, result, cx| {
                            this_img
                                .update(cx, |composer, cx| {
                                    composer.staging_attachments =
                                        composer.staging_attachments.saturating_sub(1);
                                    match result {
                                        Ok(Reply::Image(image)) => {
                                            if composer.images.len() < MAX_IMAGES {
                                                composer.images.push(image);
                                            } else {
                                                composer.attachment_errors.push(ErrorReport::new(
                                                    ErrorKind::InvalidRequest,
                                                    "Attach at most four images.",
                                                ));
                                            }
                                        }
                                        Ok(_) => {
                                            composer.attachment_errors.push(ErrorReport::new(
                                                ErrorKind::Protocol,
                                                "Unexpected response to an image attachment.",
                                            ));
                                        }
                                        Err(report) => {
                                            composer.attachment_errors.push(report);
                                        }
                                    }
                                    cx.notify();
                                })
                                .ok();
                        },
                    );
                });
            }
        })
        .detach();
    }

    /// Merge text and image attachments returned by `Command::AttachPaths`
    /// without letting an unsupported image discard valid text documents.
    fn apply_attached_paths(&mut self, read: a206_core::AttachedPaths, image_input: Option<bool>) {
        let outcome = stage_text_and_filter_images(
            &mut self.attachments,
            self.images.len(),
            read.attachments,
            read.images,
            Vec::new(),
            image_input,
        );
        self.images.extend(outcome.images);
        self.attachment_errors = outcome.errors;
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        let thread = self.thread;
        self.shell.gateway.update(cx, |gateway, cx| {
            gateway.send("Stopping the run", Command::CancelRun { thread }, cx);
        });
    }

    fn pause_run(&mut self, cx: &mut Context<Self>) {
        let thread = self.thread;
        self.shell.gateway.update(cx, |gateway, cx| {
            gateway.send("Pausing the run", Command::PauseRun { thread }, cx);
        });
    }

    fn resume_run(&mut self, cx: &mut Context<Self>) {
        let thread = self.thread;
        self.shell.gateway.update(cx, |gateway, cx| {
            gateway.send("Resuming the run", Command::ResumeRun { thread }, cx);
        });
    }

    fn switch_to_native(&mut self, cx: &mut Context<Self>) {
        let Some(thread) = self.shell.gateway.read(cx).snapshot.thread(self.thread) else {
            return;
        };
        let command = Command::SetBackend {
            thread: thread.id,
            backend: CodingBackend::Native,
            capabilities: thread.kept_on(CodingBackend::Native),
        };
        self.shell.gateway.update(cx, |gateway, cx| {
            gateway.send("Switching to Agent 206 (Native)", command, cx);
        });
    }

    /// Have the conversation answered by what was `picked`, with the menus or
    /// by a command written as `draft`.
    fn picked(
        &mut self,
        picked: &Picked,
        draft: Option<String>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let gateway = self.shell.gateway.clone();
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
                // Choosing a provider model always moves off any external coding
                // backend (ACP, Codex, or Claude Agent) back to Native. When the
                // thread already holds this model, switch the backend directly
                // without a redundant ConfigureThread (matching the Dioxus client).
                if thread.backend != CodingBackend::Native && thread.model.as_ref() == Some(model) {
                    (
                        Command::SetBackend {
                            thread: id,
                            backend: CodingBackend::Native,
                            capabilities: thread.kept_on(CodingBackend::Native),
                        },
                        None,
                    )
                } else {
                    let command = Command::ConfigureThread {
                        id,
                        mode: thread.mode,
                        model: Some(model.clone()),
                        subagent_models: thread.subagent_models.clone(),
                    };
                    let native =
                        (thread.backend != CodingBackend::Native).then(|| Command::SetBackend {
                            thread: id,
                            backend: CodingBackend::Native,
                            capabilities: thread.kept_on(CodingBackend::Native),
                        });
                    (command, native)
                }
            }
        };
        let (pick, handle) = (self.pick.clone(), window.window_handle());
        let written = draft.map(|draft| self.give_back(draft, window, cx));
        // Once the gateway is free: the menus read it.
        let refused = move |cx: &mut App| {
            if let Some(written) = written {
                written(cx);
            }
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
        let gateway = self.shell.gateway.read(cx);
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
        // A helper keeps what it was started with, an agent under the user's
        // own sign-in does not answer a messenger chat, and one that keeps
        // files of its own works in no sealed environment.
        let helper = thread.parent.is_some();
        let offered = !helper && thread.chat.is_none() && !gateway.is_sealed();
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
        let gateway = self.shell.gateway.clone();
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

    fn approval_menu(&self, thread: &Thread) -> Option<gpui_kit::AnyElement> {
        if thread.backend != CodingBackend::Native {
            return None;
        }
        let current = thread.approval_mode;
        let thread_id = thread.id;
        let gateway = self.shell.gateway.clone();
        Some(ui::marked(
            "Approvals",
            Button::new("approval-menu")
                .outline()
                .small()
                .dropdown_caret(true)
                .label(current.label())
                .accessibility_label("Approvals")
                .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                    for mode in ApprovalMode::ALL {
                        let gateway = gateway.clone();
                        menu = menu.item(
                            PopupMenuItem::new(mode.label())
                                .checked(mode == current)
                                .on_click(move |_, _, cx| {
                                    gateway.update(cx, |gateway, cx| {
                                        gateway.send(
                                            "Changing approval mode",
                                            Command::SetApprovalMode {
                                                thread: thread_id,
                                                mode,
                                            },
                                            cx,
                                        );
                                    });
                                }),
                        );
                    }
                    menu
                }),
        ))
    }

    fn effort_menu(&self, thread: &Thread, cx: &mut Context<Self>) -> Option<gpui_kit::AnyElement> {
        if thread.backend == CodingBackend::Acp {
            return None;
        }
        let gateway = self.shell.gateway.read(cx);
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
        let entity = self.shell.gateway.clone();
        let label = match &current {
            Some(effort) if effort == "none" => "No reasoning".to_owned(),
            Some(effort) => format!("Effort: {effort}"),
            None => "Auto effort".to_owned(),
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
                        let words = match effort.as_deref() {
                            None => "Auto effort".to_owned(),
                            Some("none") => "No reasoning".to_owned(),
                            Some(other) => other.to_owned(),
                        };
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

    /// Compact context meter + how much is granted, API balance + run cost, and latest
    /// output speed widgets; clicking context/balance opens Conversation Details.
    fn usage_widgets(
        &self,
        thread: &Thread,
        snapshot: &Snapshot,
        speed: Option<String>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let c = Colors::of(cx);
        let selected = Selected::of(snapshot, thread);
        let limit = selected.model.and_then(|m| m.context_limit);
        let used = thread.usage.as_ref().and_then(|u| u.input_tokens);
        let pct = context_percent(used, limit);
        let ctx_text = format!("{} / {} ctx", short_tokens(used), short_tokens(limit));
        let grants = ui::count(thread.grant.capabilities.len(), "grant", "grants");
        let balance = balance_label(selected.catalog);
        let cost = thread
            .run_usage
            .as_ref()
            .and_then(|u| u.cost)
            .map(|v| format!("Cost {v:.4}"))
            .unwrap_or_else(|| "Cost —".to_owned());

        let id = self.thread;
        let shell_ctx = self.shell.clone();
        let shell_bal = self.shell.clone();

        let meter = pct.map(|p| {
            let fill_color = if p >= 85.0 { c.danger } else { c.accent };
            let fill_w = (p / 100.0 * 32.0).clamp(2.0, 32.0);
            div()
                .w(px(32.))
                .h(px(6.))
                .rounded_full()
                .bg(c.sunken)
                .overflow_hidden()
                .child(div().h_full().w(px(fill_w)).rounded_full().bg(fill_color))
        });

        let context_widget = div()
            .id("composer-context-widget")
            .debug_selector(|| "Context widget".to_owned())
            .flex()
            .items_center()
            .gap_1p5()
            .px_2()
            .py_1()
            .rounded_md()
            .text_xs()
            .text_color(if pct.is_some_and(|p| p >= 85.0) {
                c.danger_text
            } else {
                c.muted
            })
            .pressable(cx)
            .hover(|el| el.bg(c.hover))
            .on_click(move |_: &ClickEvent, window, cx| {
                crate::details::open(&shell_ctx, id, window, cx);
            })
            .children(meter)
            .child(SharedString::from(ctx_text))
            .child(SharedString::from(format!("· {grants}")));

        let balance_widget = div()
            .id("composer-balance-widget")
            .debug_selector(|| "Balance widget".to_owned())
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .rounded_md()
            .text_xs()
            .text_color(c.muted)
            .pressable(cx)
            .hover(|el| el.bg(c.hover))
            .on_click(move |_: &ClickEvent, window, cx| {
                crate::details::open(&shell_bal, id, window, cx);
            })
            .child(SharedString::from(format!("{balance} · {cost}")));

        div()
            .flex()
            .items_center()
            .gap_1()
            .child(context_widget)
            .child(balance_widget)
            .children(speed.map(|s| {
                div()
                    .px_1p5()
                    .text_xs()
                    .text_color(c.muted)
                    .child(SharedString::from(s))
            }))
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

/// "Model · Provider", from the catalog when it lists the model, with the mark
/// of a provider that a sealed environment does not secure.
pub fn model_label(key: &ModelKey, snapshot: &Snapshot) -> String {
    let name = snapshot
        .catalogs
        .iter()
        .find(|c| c.provider == key.provider)
        .and_then(|c| c.models.iter().find(|m| m.key == *key))
        .map(|m| m.name.clone())
        .unwrap_or_else(|| key.model.clone());
    match snapshot.provider(key.provider) {
        Some(provider) => {
            a206_core::words::with_mark(provider, format!("{name} · {}", provider.label))
        }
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
        let (thread, speed, snapshot, ready) = {
            let gateway = self.shell.gateway.read(cx);
            let Some(full_thread) = gateway.snapshot.thread(self.thread) else {
                return div();
            };
            let speed = timing::latest_rate(full_thread).map(timing::rate);
            (
                crate::chat::conversation::without_messages(full_thread),
                speed,
                gateway.snapshot.clone(),
                gateway.ready(),
            )
        };
        let running = thread.state.is_active();
        let steerable = can_steer(&thread);
        let has_model = has_a_model(&thread);
        let typed_nonempty = !self.text.read(cx).value().trim().is_empty();
        // A command needs no model, and says itself why it cannot run.
        let command = !matches!(
            slash::parse(self.text.read(cx).value().trim_end(), &Skills::default()),
            Ok(Typed::Send(_))
        );
        let sendable = command && ready
            || self.can_send(cx)
                && (typed_nonempty || !self.attachments.is_empty() || !self.images.is_empty());

        let steer_btn = steerable.then(|| {
            ui::marked(
                "Steer run",
                IconButton::new(
                    "steer-run",
                    IconName::Send,
                    crate::ui::name("Add to the running response"),
                )
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Sm)
                .disabled(!ready || !typed_nonempty)
                .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
            )
        });
        let pause_btn = a206_core::words::pausable(&thread).then(|| {
            ui::marked(
                "Pause run",
                IconButton::new(
                    "pause-run",
                    IconName::Pause,
                    crate::ui::name("Pause before its next step"),
                )
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Sm)
                .disabled(!ready)
                .on_click(cx.listener(|this, _, _, cx| this.pause_run(cx))),
            )
        });
        let resume_btn = a206_core::words::resumable(&thread).then(|| {
            ui::marked(
                "Resume run",
                IconButton::new(
                    "resume-run",
                    IconName::Play,
                    crate::ui::name("Resume response"),
                )
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Sm)
                .disabled(!ready)
                .on_click(cx.listener(|this, _, _, cx| this.resume_run(cx))),
            )
        });

        let action = if running {
            IconButton::new("stop-run", IconName::Stop, crate::ui::name("Stop"))
                .variant(ButtonVariant::Secondary)
                .size(ButtonSize::Sm)
                .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
                .into_any_element()
        } else {
            IconButton::new(
                "send-message",
                IconName::Send,
                crate::ui::name(if command { "Run command" } else { "Send" }),
            )
            .variant(ButtonVariant::Primary)
            .size(ButtonSize::Sm)
            .disabled(!sendable)
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)))
            .into_any_element()
        };

        let attach_btn = ui::marked(
            "Attach files",
            IconButton::new(
                "attach-files",
                IconName::Attach,
                crate::ui::name(if cx.can_select_mixed_files_and_dirs() {
                    "Attach files or folders"
                } else {
                    "Attach files"
                }),
            )
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::Sm)
            .disabled(!ready || running || self.staging_attachments > 0)
            .on_click(cx.listener(|this, _, _, cx| this.attach_files(cx))),
        );
        let attach_folder_btn = (!cx.can_select_mixed_files_and_dirs()).then(|| {
            ui::marked(
                "Attach folders",
                IconButton::new(
                    "attach-folders",
                    IconName::Folder,
                    crate::ui::name("Attach folders"),
                )
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Sm)
                .disabled(!ready || running || self.staging_attachments > 0)
                .on_click(cx.listener(|this, _, _, cx| this.attach_folders(cx))),
            )
        });
        let (shell_prompts, mode) = (self.shell.clone(), thread.mode);
        let prompts_btn = ui::marked(
            "Edit mode prompts",
            IconButton::new(
                "edit-mode-prompts",
                IconName::Edit,
                crate::ui::name("Edit mode prompts"),
            )
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::Sm)
            .disabled(!ready)
            .on_click(move |_, window, cx| {
                general::open_mode(&shell_prompts, mode, window, cx);
            }),
        );

        let effort = self.effort_menu(&thread, cx);
        let approval_menu = self.approval_menu(&thread);
        let mode_menu = self.mode_menu(&thread);
        let usage = self.usage_widgets(&thread, &snapshot, speed, cx);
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

        let backend_editable = !running && thread.parent.is_none() && thread.agent.is_none();
        // When a thread is bound to a provider-backed external CLI backend
        // (`Codex` or `ClaudeAgent`), make it immediately visible and offer
        // one-click switching back to Native when permissions are editable.
        let external_backend_bar = matches!(
            thread.backend,
            CodingBackend::Codex | CodingBackend::ClaudeAgent
        )
        .then(|| {
            div()
                .px_3()
                .pt_2()
                .flex()
                .items_center()
                .gap_2()
                .child(ui::chip(
                    format!("Engine: {}", thread.backend.label()),
                    Tone::Warning,
                    cx,
                ))
                .child(ui::small(
                    "External coding backend is active for this conversation.",
                    cx,
                ))
                .child(div().flex_1())
                .when(backend_editable, |bar| {
                    bar.child(ui::button(
                        "composer-switch-native",
                        "Switch to Native",
                        ButtonVariant::Secondary,
                        ready,
                        cx.listener(|this, _, _, cx| this.switch_to_native(cx)),
                    ))
                })
        });

        let field = ui::text_frame().px_2().pt_2().child(ui::filled(
            "Message",
            Textarea::new(&self.text).appearance(false),
        ));
        let field = self.offer_keys(cx).child(field);

        let steering_banner = (!thread.steering.is_empty()).then(|| {
            let mut list = div().px_3().pt_1().flex().flex_col().gap_1();
            for msg in &thread.steering {
                list = list.child(
                    div()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(c.subtle)
                        .text_xs()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(ui::chip("Queued next", Tone::Info, cx))
                        .child(ui::clipped(msg.text.clone())),
                );
            }
            list
        });

        let staged_attachments =
            (!self.attachments.is_empty() || !self.images.is_empty()).then(|| {
                let mut row = div()
                    .px_3()
                    .pb_1()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1p5();
                for (idx, file) in self.attachments.iter().enumerate() {
                    row = row.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .py_0p5()
                            .rounded_md()
                            .bg(c.subtle)
                            .text_xs()
                            .text_color(c.text)
                            .child(
                                Icon::new(
                                    SharedString::from(format!("staged-icon-{idx}")),
                                    IconName::Attach,
                                )
                                .size(IconSize::Sm)
                                .decorative(),
                            )
                            .child(file.name.clone())
                            .child(
                                IconButton::new(
                                    SharedString::from(format!("remove-staged-{idx}")),
                                    IconName::Close,
                                    crate::ui::name(&format!("Remove attachment {}", file.name)),
                                )
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .on_click(cx.listener(
                                    move |this, _: &ClickEvent, _, cx| {
                                        if idx < this.attachments.len() {
                                            this.attachments.remove(idx);
                                            cx.notify();
                                        }
                                    },
                                )),
                            ),
                    );
                }
                for (idx, img) in self.images.iter().enumerate() {
                    row = row.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .py_0p5()
                            .rounded_md()
                            .bg(c.subtle)
                            .text_xs()
                            .text_color(c.text)
                            .child(
                                Icon::new(
                                    SharedString::from(format!("staged-img-icon-{idx}")),
                                    IconName::File,
                                )
                                .size(IconSize::Sm)
                                .decorative(),
                            )
                            .child(img.name.clone())
                            .child(
                                IconButton::new(
                                    SharedString::from(format!("remove-staged-img-{idx}")),
                                    IconName::Close,
                                    crate::ui::name(&format!("Remove image {}", img.name)),
                                )
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .on_click(cx.listener(
                                    move |this, _: &ClickEvent, _, cx| {
                                        if idx < this.images.len() {
                                            this.images.remove(idx);
                                            cx.notify();
                                        }
                                    },
                                )),
                            ),
                    );
                }
                row
            });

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
                    .children(external_backend_bar)
                    .children(self.offers_list(cx))
                    .children(self.refused.as_ref().map(|report| {
                        div()
                            .debug_selector(|| "refused-command".to_owned())
                            .px_3()
                            .pt_2()
                            .child(ui::problem("The command did not run", report, cx))
                    }))
                    .child(field)
                    .children(steering_banner)
                    .children(staged_attachments)
                    .when(self.staging_attachments > 0, |box_div| {
                        box_div.child(div().px_3().pb_1().child(ui::chip(
                            "Attaching files…",
                            Tone::Info,
                            cx,
                        )))
                    })
                    .children((!self.attachment_errors.is_empty()).then(|| {
                        let ring = vec![
                            BoxShadow::new(
                                px(0.),
                                px(0.),
                                cx.fc_theme().color(Token::ColorFocusRingOffset),
                            )
                            .spread_radius(px(3.))
                            .inset(),
                            BoxShadow::new(
                                px(0.),
                                px(0.),
                                cx.fc_theme().color(Token::ColorFocusRing),
                            )
                            .spread_radius(px(2.))
                            .inset(),
                        ];
                        div().px_3().pb_1().child(
                            div()
                                .id("attachment-errors")
                                .debug_selector(|| "attachment-errors".to_owned())
                                .track_focus(&self.attachment_errors_focus)
                                .track_scroll(&self.attachment_errors_scroll)
                                .tab_index(0)
                                .rounded_md()
                                .focus_visible(|it| it.shadow(ring))
                                .max_h(px(120.))
                                .overflow_y_scroll()
                                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                                    let cur = this.attachment_errors_scroll.offset();
                                    let max_y = this.attachment_errors_scroll.max_offset().y;
                                    if let Some(next_y) =
                                        scroll_offset_for_key(&event.keystroke.key, cur.y, max_y)
                                    {
                                        this.attachment_errors_scroll
                                            .set_offset(point(cur.x, next_y));
                                        cx.stop_propagation();
                                        cx.notify();
                                    }
                                }))
                                .child(
                                    div().flex().flex_col().gap_1().children(
                                        self.attachment_errors
                                            .iter()
                                            .map(|report| ui::problem("Not attached", report, cx)),
                                    ),
                                ),
                        )
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .pb_2()
                            .child(attach_btn)
                            .children(attach_folder_btn)
                            .child(picks)
                            .child(mode_menu)
                            .children(approval_menu)
                            .children(effort)
                            .child(div().flex_1())
                            .child(usage)
                            .child(prompts_btn)
                            .children(steer_btn)
                            .children(resume_btn)
                            .children(pause_btn)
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

struct LocalAttachmentRead {
    texts: Vec<TextAttachment>,
    images: Vec<(String, Vec<u8>)>,
    errors: Vec<ErrorReport>,
}

struct FilteredImages<Img> {
    images: Vec<Img>,
    errors: Vec<ErrorReport>,
}

/// Read desktop-picked paths locally for a remote SSH gateway, reusing
/// `a206_runtime::attach::read` for bounded I/O, credential-path protection,
/// NUL rejection, and secret redaction. Clears `TextAttachment::path` so
/// desktop paths are not misattributed to the remote gateway host.
fn read_local_attachments(
    paths: &[String],
    rules: &a206_runtime::attach::Rules,
    room: usize,
) -> LocalAttachmentRead {
    if paths.len() > a206_runtime::attach::MAX_PATHS {
        return LocalAttachmentRead {
            texts: Vec::new(),
            images: Vec::new(),
            errors: vec![a206_runtime::error::report(
                &a206_runtime::attach::AttachError::TooMany,
            )],
        };
    }
    let mut remaining = room.min(a206_runtime::attach::MAX_ROOM);
    let mut texts = Vec::new();
    let mut images = Vec::new();
    let mut errors = Vec::new();
    for path in paths {
        match a206_runtime::attach::read(rules, path, remaining) {
            Ok(a206_runtime::attach::Attached::Text(mut attachment)) => {
                attachment.path = None;
                remaining = remaining.saturating_sub(attachment.text.len());
                texts.push(attachment);
            }
            Ok(a206_runtime::attach::Attached::Image { name, data }) => {
                images.push((name, data));
            }
            Err(err) => {
                errors.push(a206_runtime::error::report(&err));
            }
        }
    }
    LocalAttachmentRead {
        texts,
        images,
        errors,
    }
}

/// Stage incoming text documents and filter incoming images independently so
/// rejecting unsupported or excess images never discards valid text documents,
/// and collect every rejection reason so none are hidden behind an earlier error.
fn stage_text_and_filter_images<Img>(
    staged_texts: &mut Vec<TextAttachment>,
    staged_image_count: usize,
    incoming_texts: Vec<TextAttachment>,
    incoming_images: Vec<Img>,
    mut errors: Vec<ErrorReport>,
    image_input: Option<bool>,
) -> FilteredImages<Img> {
    if !incoming_texts.is_empty() {
        if staged_texts.len() + incoming_texts.len() > MAX_TEXT_ATTACHMENTS {
            errors.push(ErrorReport::new(
                ErrorKind::InvalidRequest,
                "Attach at most eight text documents.",
            ));
        } else {
            staged_texts.extend(incoming_texts);
        }
    }
    let images = if incoming_images.is_empty() {
        Vec::new()
    } else if image_input == Some(false) {
        errors.push(ErrorReport::new(
            ErrorKind::InvalidRequest,
            "The selected model's API reports that it does not accept images.",
        ));
        Vec::new()
    } else if staged_image_count + incoming_images.len() > MAX_IMAGES {
        errors.push(ErrorReport::new(
            ErrorKind::InvalidRequest,
            "Attach at most four images.",
        ));
        Vec::new()
    } else {
        incoming_images
    };
    FilteredImages { images, errors }
}

/// Next vertical scroll offset for keyboard navigation inside a scrollable
/// notice pane (`cur_y` is in `[-max_y, 0]`); returns `None` for keys like Tab
/// that should continue normal focus traversal.
fn scroll_offset_for_key(key: &str, cur_y: Pixels, max_y: Pixels) -> Option<Pixels> {
    let min_y = -max_y.max(px(0.));
    let next = match key {
        "down" => (cur_y - px(32.)).max(min_y),
        "up" => (cur_y + px(32.)).min(px(0.)),
        "pagedown" => (cur_y - px(100.)).max(min_y),
        "pageup" => (cur_y + px(100.)).min(px(0.)),
        "home" => px(0.),
        "end" => min_y,
        _ => return None,
    };
    Some(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyboard_scroll_reaches_clipped_attachment_errors_without_trapping_tab() {
        let max_y = px(240.);
        assert_eq!(scroll_offset_for_key("down", px(0.), max_y), Some(px(-32.)));
        assert_eq!(
            scroll_offset_for_key("pagedown", px(-32.), max_y),
            Some(px(-132.))
        );
        assert_eq!(
            scroll_offset_for_key("end", px(-132.), max_y),
            Some(px(-240.))
        );
        assert_eq!(
            scroll_offset_for_key("pageup", px(-240.), max_y),
            Some(px(-140.))
        );
        assert_eq!(scroll_offset_for_key("up", px(-10.), max_y), Some(px(0.)));
        assert_eq!(
            scroll_offset_for_key("home", px(-140.), max_y),
            Some(px(0.))
        );
        assert_eq!(scroll_offset_for_key("tab", px(-32.), max_y), None);
    }

    #[test]
    fn unsupported_images_keep_valid_text_attachments_and_preserve_all_errors() {
        let mut staged = Vec::new();
        let read_err = ErrorReport::new(
            ErrorKind::InvalidRequest,
            "archive.bin is not UTF-8 text or a PNG, JPEG, GIF or WebP image",
        );
        let outcome = stage_text_and_filter_images(
            &mut staged,
            0,
            vec![TextAttachment::new(
                "notes.txt".to_owned(),
                "hello world".to_owned(),
            )],
            vec![("photo.png".to_owned(), vec![1, 2, 3])],
            vec![read_err],
            Some(false),
        );
        assert_eq!(staged.len(), 1);
        assert_eq!(staged[0].name, "notes.txt");
        assert!(outcome.images.is_empty());
        assert_eq!(
            outcome.errors.len(),
            2,
            "both the binary read failure and unsupported image refusal must be reported"
        );
        assert_eq!(outcome.errors[0].kind, ErrorKind::InvalidRequest);
        assert_eq!(outcome.errors[1].kind, ErrorKind::InvalidRequest);
        assert!(outcome.errors[1].message.contains("does not accept images"));
    }

    #[test]
    fn remote_ssh_local_reader_enforces_credential_policy_and_clears_gateway_path() {
        let base = std::env::temp_dir().join(format!("a206-composer-attach-{}", Id::new_v4()));
        let state_root = base.join("state");
        let work = base.join("work");
        std::fs::create_dir_all(&state_root).unwrap();
        std::fs::create_dir_all(&work).unwrap();

        let text_path = work.join("notes.txt");
        std::fs::write(&text_path, "plain local text").unwrap();

        let png_path = work.join("pixel.png");
        let png_header = [
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R',
        ];
        std::fs::write(&png_path, png_header).unwrap();

        let binary_path = work.join("archive.bin");
        std::fs::write(&binary_path, [0_u8, 1, 2, 3]).unwrap();

        let secret_path = state_root.join("vault.db");
        std::fs::write(&secret_path, "should not be read").unwrap();

        let rules = a206_runtime::attach::local_rules(Some(state_root));
        let paths = vec![
            text_path.to_string_lossy().into_owned(),
            png_path.to_string_lossy().into_owned(),
            binary_path.to_string_lossy().into_owned(),
            secret_path.to_string_lossy().into_owned(),
        ];
        let read = read_local_attachments(&paths, &rules, TEXT_ATTACHMENT_LIMIT);
        std::fs::remove_dir_all(&base).ok();

        assert_eq!(read.texts.len(), 1);
        assert_eq!(read.texts[0].name, "notes.txt");
        assert_eq!(read.texts[0].text, "plain local text");
        assert!(
            read.texts[0].path.is_none(),
            "desktop-local paths must not be tagged as gateway host paths"
        );
        assert_eq!(read.images.len(), 1);
        assert_eq!(read.images[0].0, "pixel.png");
        assert_eq!(
            read.errors.len(),
            2,
            "every rejected file (binary + protected) must produce a structured error"
        );
        assert_eq!(read.errors[0].kind, ErrorKind::InvalidRequest);
        assert_eq!(read.errors[1].kind, ErrorKind::PermissionDenied);
    }
}
