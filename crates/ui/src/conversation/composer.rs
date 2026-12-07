//! The message composer: one growing text field with its toolbar of
//! attachments, run settings, usage widgets and send controls.
use super::{Drafts, Selected, Unsent, inspector};
use crate::{State, dispatch, route::Route};
use a206_core::{
    CodingBackend, Command, ErrorKind, ErrorReport, ImageAttachment, Reply, RunState,
    TextAttachment, Thread,
};
use fc_dioxus::prelude::*;
use uuid::Uuid;
mod attach;
mod model_selector;
mod usage;
use attach::{AttachButton, StagedAttachments, rejected};

/// What a conversation's composer offers.
#[derive(Debug, PartialEq)]
pub(super) struct Offers {
    /// A response is running or being requested: Send becomes Stop.
    pub(super) running: bool,
    /// Enter adds the draft to the running response.
    pub(super) steerable: bool,
}
/// `sending` is this composer's `Send`, pending until its run ends;
/// `steering` is a `Steer` it has not yet had answered.
pub(super) fn offers(thread: &Thread, sending: bool, steering: bool) -> Offers {
    let active = thread.state == RunState::Running;
    Offers {
        running: active || sending,
        // A native run takes further messages while it works, including the
        // run this composer started, one steered message at a time.
        steerable: active && thread.backend == CodingBackend::Native && !steering,
    }
}

/// What the composer's primary button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Primary {
    Send,
    /// Run the typed slash command, such as `/pause`, even during a run.
    Run,
    Stop,
}

fn primary(running: bool, typed_command: bool) -> Primary {
    match (running, typed_command) {
        (_, true) => Primary::Run,
        (true, false) => Primary::Stop,
        (false, false) => Primary::Send,
    }
}

/// A conversation's unsent draft, as signals kept in step with [`Drafts`] so
/// it outlives this composer.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Draft {
    pub(super) text: Signal<String>,
    pub(super) attachments: Signal<Vec<TextAttachment>>,
    pub(super) images: Signal<Vec<ImageAttachment>>,
}
impl Draft {
    fn is_empty(&self) -> bool {
        self.text.read().trim().is_empty()
            && self.attachments.read().is_empty()
            && self.images.read().is_empty()
    }
}
fn use_draft(id: Uuid) -> Draft {
    let Drafts(mut drafts) = use_context::<Drafts>();
    let saved = use_hook(|| drafts.peek().get(&id).cloned().unwrap_or_default());
    let draft = Draft {
        text: use_signal(|| saved.text.clone()),
        attachments: use_signal(|| saved.attachments.clone()),
        images: use_signal(|| saved.images.clone()),
    };
    use_effect(move || {
        let unsent = Unsent {
            text: (draft.text)(),
            attachments: (draft.attachments)(),
            images: (draft.images)(),
        };
        let mut all = drafts.write();
        if unsent == Unsent::default() {
            all.remove(&id);
        } else {
            all.insert(id, unsent);
        }
    });
    draft
}

/// The composer of one conversation. `submitting` and `steering` belong to
/// the conversation, whose transcript shows a pending send as running.
#[component]
pub(super) fn Composer(
    thread: Thread,
    submitting: Signal<bool>,
    steering: Signal<bool>,
) -> Element {
    let mut state = use_context::<State>();
    let id = thread.id;
    let draft = use_draft(id);
    let Draft {
        text: mut typed_text,
        mut attachments,
        mut images,
    } = draft;
    let mut attachment_error = use_signal(|| None::<ErrorReport>);
    let mut command_error = use_signal(|| None::<ErrorReport>);
    let reading_files = use_signal(|| false);
    let Offers { running, steerable } = offers(&thread, submitting(), steering());
    let has_model = thread.model.is_some();
    let mut submit = move || {
        // A slash command runs instead of sending; anything else is a message.
        // A failed send restores what was typed, so `//new` stays escaped.
        let typed = typed_text().trim().to_owned();
        let text = match crate::slash::parse(&typed) {
            Ok(crate::slash::Typed::Send(text)) => text,
            Ok(crate::slash::Typed::Run(slash)) => {
                // The conversation as the gateway last reported it.
                let resolved = {
                    let snapshot = state.data.peek();
                    snapshot
                        .thread(id)
                        .ok_or_else(|| rejected("This conversation is no longer available"))
                        .and_then(|thread| {
                            crate::slash::resolve(slash, thread, &snapshot, state.ready())
                        })
                };
                match resolved {
                    Ok(command) => {
                        typed_text.set(String::new());
                        command_error.set(None);
                        crate::slash::run(state, command);
                    }
                    Err(report) => {
                        crate::error::record("slash_command", &report);
                        command_error.set(Some(report));
                    }
                }
                return;
            }
            Err(report) => {
                crate::error::record("slash_command", &report);
                command_error.set(Some(report));
                return;
            }
        };
        if steerable && !text.is_empty() {
            steering.set(true);
            typed_text.set(String::new());
            spawn(async move {
                match crate::call(Command::Steer { thread: id, text }).await {
                    Ok(_) => state.error.set(None),
                    Err(error) => {
                        typed_text.set(typed);
                        state.error.set(Some(error));
                    }
                }
                steering.set(false);
                crate::refresh(state).await;
            });
            return;
        }
        if !running && has_model && !reading_files() && !draft.is_empty() {
            let files = attachments();
            let pictures = images();
            if text.len() + files.iter().map(|a| a.text.len()).sum::<usize>() > attach::TEXT_LIMIT {
                attachment_error.set(Some(rejected("Message and attachments exceed 128 KiB")));
                return;
            }
            submitting.set(true);
            typed_text.set(String::new());
            attachments.set(vec![]);
            images.set(vec![]);
            spawn(async move {
                let result = crate::call(Command::Send {
                    thread: id,
                    text,
                    attachments: files.clone(),
                    images: pictures.clone(),
                })
                .await;
                match result {
                    Ok(Reply::Thread(_)) => {
                        state.status.set(String::new());
                        state.error.set(None);
                    }
                    other => {
                        typed_text.set(typed);
                        attachments.set(files);
                        images.set(pictures);
                        state.error.set(Some(match other {
                            Err(error) => error,
                            _ => ErrorReport::new(ErrorKind::Protocol, "Unexpected send response"),
                        }));
                    }
                }
                submitting.set(false);
                crate::refresh(state).await;
            });
        }
    };
    let image_input = Selected::of(&state.data.read(), &thread)
        .model
        .and_then(|m| m.image_input);
    let details = use_id();
    // A command needs no model; Send runs it (or says why it cannot run).
    let typed_command = !matches!(
        crate::slash::parse(typed_text().trim()),
        Ok(crate::slash::Typed::Send(_))
    );
    let primary = primary(running, typed_command);
    let can_send = running || typed_command || (has_model && !reading_files() && !draft.is_empty());
    rsx! { div { class: "a206-composer",
        Card { as_: CardTag::Div, variant: CardVariant::Elevated, class: "a206-compose-surface", role: "group", aria_label: "Message composer",
            SlashSuggestions { draft: typed_text }
            if let Some(report) = command_error() { crate::error::ErrorNotice { report, title: "Command not run".to_string(), dismiss: move |_| command_error.set(None) } }
            div { class: "a206-compose-entry", onkeydown: move |event: KeyboardEvent| {
                if event.key() == Key::Enter && !event.is_composing() && !event.modifiers().shift() { event.prevent_default(); submit(); }
                // Tab completes a command once; with nothing left to add it moves focus as usual.
                else if event.key() == Key::Tab && !event.modifiers().shift()
                    && let Some(completion) = crate::slash::suggestions(&typed_text()).first().map(|spec| spec.completion()).filter(|c| *c != typed_text()) {
                    event.prevent_default();
                    typed_text.set(completion);
                }
            },
                Textarea { class: "a206-compose-input", aria_label: "Message your agent", rows: "1", autosize: true,
                    placeholder: if has_model { "Describe what you'd like to do… (/ for commands)" } else { "Choose a model to start… (/ for commands)" },
                    value: ReadSignal::from(typed_text), readonly: running && !steerable,
                    oninput: move |value| { typed_text.set(value); if command_error.peek().is_some() { command_error.set(None); } },
                }
            }
            SteeredMessages { texts: thread.steering.iter().map(|m| m.text.clone()).collect::<Vec<_>>() }
            StagedAttachments { draft, running, image_input }
            if let Some(report) = attachment_error() { crate::error::ErrorNotice { report, title: "Attachment not added".to_string(), dismiss: move |_| attachment_error.set(None) } }

            div { class: "a206-compose-toolbar",
                div { class: "a206-compose-selectors",
                    AttachButton { draft, image_input, running, reading: reading_files, error: attachment_error }
                    RunSettings { thread: thread.clone(), running }
                }
                div { class: "a206-compose-widgets",
                    usage::UsageWidgets { thread: thread.clone(), details: details.clone() }
                    LinkButton { icon_label: name!("Edit mode prompts"), title: "Edit mode prompts", size: ButtonSize::Sm, variant: ButtonVariant::Ghost,
                        href: Route::Prompts {}.to_string(), Icon { name: IconName::Settings } }
                    if steerable {
                        IconButton { icon: IconName::Send, label: name!("Add to the running response"),
                            title: "Add to the running response · Enter",
                            size: ButtonSize::Sm, variant: ButtonVariant::Ghost,
                            availability: if typed_text().trim().is_empty() { Availability::Disabled } else { Availability::Enabled },
                            onclick: move |_| submit(),
                        }
                    }
                    if crate::running::resumable(&thread) {
                        IconButton { icon: IconName::Play, label: name!("Resume response"), title: "Resume response",
                            size: ButtonSize::Sm, variant: ButtonVariant::Ghost,
                            onclick: move |_| dispatch(state, Command::ResumeRun { thread: id }),
                        }
                    }
                    if crate::running::pausable(&thread) {
                        IconButton { icon: IconName::Pause, label: name!("Pause response"), title: "Pause before its next step",
                            size: ButtonSize::Sm, variant: ButtonVariant::Ghost,
                            onclick: move |_| dispatch(state, Command::PauseRun { thread: id }),
                        }
                    }
                    IconButton { icon: if primary == Primary::Stop { IconName::Stop } else { IconName::ArrowUp },
                        label: match primary { Primary::Stop => name!("Stop response"), Primary::Run => name!("Run command"), Primary::Send => name!("Send message") },
                        title: match primary { Primary::Stop => "Stop response", Primary::Run => "Run command · Enter", Primary::Send => "Send · Enter (Shift+Enter for a new line)" },
                        class: "a206-compose-send", size: ButtonSize::Sm, variant: ButtonVariant::Primary,
                        availability: if can_send { Availability::Enabled } else { Availability::Disabled },
                        onclick: move |_| { if primary == Primary::Stop { dispatch(state, Command::CancelRun { thread: id }); } else { submit(); } }
                    }
                }
            }
            DetailsPopover { id: details, thread }
        }
    } }
}

/// Slash commands matching what is typed; choosing one completes it.
#[component]
fn SlashSuggestions(draft: Signal<String>) -> Element {
    let commands = crate::slash::suggestions(&draft());
    if commands.is_empty() {
        return rsx! {};
    }
    rsx! { List { class: "a206-slash-commands", aria_label: "Commands · Tab completes the first",
        for spec in commands.iter().copied() {
            ListItem { key: "{spec.name}", headline: rsx! { "{spec.usage()}" }, supporting: rsx! { "{spec.about}" },
                action: ListAction::Button(EventHandler::new(move |_| draft.set(spec.completion()))) }
        }
    } }
}

/// Messages steered into the running response that it has not read yet.
#[component]
fn SteeredMessages(texts: Vec<String>) -> Element {
    if texts.is_empty() {
        return rsx! {};
    }
    rsx! { List { class: "a206-steered", aria_label: "Messages waiting for the running response",
        for (index, text) in texts.iter().enumerate() {
            ListItem { key: "{index}", overline: rsx! { "Read before its next step" }, headline: rsx! { "{text}" } }
        }
    } }
}

/// The conversation's mode, model and reasoning effort.
#[component]
fn RunSettings(thread: Thread, running: bool) -> Element {
    let state = use_context::<State>();
    let id = thread.id;
    let mode_value = crate::use_thread(id, |t| t.mode.label().to_owned());
    // An unset effort shows as the "Auto effort" choice.
    let effort_value = crate::use_thread(id, |t| t.effort.clone().unwrap_or_default());
    let efforts = Selected::of(&state.data.read(), &thread)
        .model
        .map(|m| m.reasoning_efforts.clone())
        .unwrap_or_default();
    let effort_options: Vec<_> = if efforts.is_empty() {
        vec![]
    } else {
        std::iter::once(SelectChoice::new("", "Auto effort"))
            .chain(efforts.into_iter().map(|v| SelectChoice::new(v.clone(), v)))
            .collect()
    };
    let availability = if running {
        Availability::Disabled
    } else {
        Availability::Enabled
    };
    let selected_model = thread.model.clone();
    let allowed_for_mode = thread.subagent_models.clone();
    rsx! {
        Select { class: "a206-compose-select a206-mode-select", label: name!("Agent mode"), value: ReadSignal::from(mode_value), availability: availability.clone(),
            options: a206_core::Mode::ALL.into_iter().map(|m| SelectChoice::new(m.label(), m.label())).collect(),
            onchange: move |value: String| { if let Some(mode) = a206_core::Mode::ALL.into_iter().find(|m| m.label() == value) { dispatch(state, Command::ConfigureThread { id, mode, model: selected_model.clone(), subagent_models: allowed_for_mode.clone() }); } }
        }
        model_selector::ModelSelector { id, model: thread.model.clone(), availability: availability.clone() }
        if !effort_options.is_empty() {
            Select { class: "a206-compose-select a206-effort-select", label: name!("Reasoning effort"), value: ReadSignal::from(effort_value),
                options: effort_options, placeholder: "Reasoning effort", title: "Reasoning effort", availability,
                onchange: move |effort: String| dispatch(state, Command::SetEffort { thread: id, effort: (!effort.is_empty()).then_some(effort) })
            }
        }
    }
}

/// What the composer's usage widgets open: the inspector parts split view
/// still needs, since it has no inspector.
#[component]
fn DetailsPopover(id: Id, thread: Thread) -> Element {
    let thread_id = thread.id;
    rsx! { Popover { id, class: "a206-chat-popover", title: rsx! { "Conversation details" },
        inspector::ThreadFacts { thread: thread.clone() }
        inspector::ContextControls { thread: thread.clone() }
        inspector::BackendControls { thread: thread.clone() }
        if thread.backend == CodingBackend::Native {
            crate::budgets::RunBudgets { key: "{thread_id}", thread: thread_id }
        }
        crate::subagents::Subagents { thread: thread_id }
    } }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::Mode;

    #[test]
    fn the_composer_steers_the_run_it_started_one_message_at_a_time() {
        let mut thread = Thread::new(Uuid::new_v4().to_string(), Mode::Chat);
        // Before the gateway reports the run, a pending Send only stops.
        assert_eq!(
            offers(&thread, true, false),
            Offers {
                running: true,
                steerable: false
            }
        );
        thread.state = RunState::Running;
        // This composer's own Send stays pending for the whole run.
        assert_eq!(
            offers(&thread, true, false),
            Offers {
                running: true,
                steerable: true
            }
        );
        assert_eq!(
            offers(&thread, false, false),
            Offers {
                running: true,
                steerable: true
            }
        );
        // Until a steered message is accepted, no second one is sent.
        assert!(!offers(&thread, true, true).steerable);
        thread.backend = CodingBackend::ALL
            .into_iter()
            .find(|b| *b != CodingBackend::Native)
            .unwrap();
        assert!(!offers(&thread, false, false).steerable);
    }

    #[test]
    fn a_typed_command_runs_from_the_button_even_during_a_run() {
        // `/pause` typed while a response runs must not stop it.
        assert_eq!(primary(true, true), Primary::Run);
        assert_eq!(primary(true, false), Primary::Stop);
        assert_eq!(primary(false, true), Primary::Run);
        assert_eq!(primary(false, false), Primary::Send);
    }
}
