//! The message composer: one growing text field with its toolbar of
//! attachments, run settings, usage widgets and send controls.
use super::{Draft, Drafts, Selected};
use crate::{State, dispatch, route::Route};
#[cfg(test)]
use a206_core::RunState;
use a206_core::slash::{Skills, Unchanged};
use a206_core::{
    ApprovalMode, CodingBackend, Command, ErrorKind, ErrorReport, Reply, Snapshot, Thread,
};
use fc_dioxus::prelude::*;
mod attach;
mod model_selector;
mod usage;
use attach::{AttachButton, FolderButton, PathSuggestions, StagedAttachments, rejected};
pub(super) use attach::{attachment_icon, attachment_label};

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
    let active = thread.state.is_active();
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
    let draft = use_context::<Drafts>().of(id);
    let Draft {
        text: mut typed_text,
        mut attachments,
        mut images,
        mut sent,
    } = draft;
    let mut attachment_error = use_signal(|| None::<ErrorReport>);
    let mut command_error = use_signal(|| None::<ErrorReport>);
    let reading_files = use_signal(|| false);
    let Offers { running, steerable } = offers(&thread, submitting(), steering());
    // A provider switched to, with none of its models chosen yet: a message
    // would still go to the provider no longer shown, so none is sent.
    let switching = use_signal(|| None::<model_selector::Switch>);
    let switched =
        model_selector::switched_to(switching.read().as_ref(), id, thread.model.as_ref()).is_some();
    // An ACP agent runs on its own model choice.
    let has_model = !switched && (thread.model.is_some() || thread.backend == CodingBackend::Acp);
    // Whether the conversation's model takes images, as its catalog lists it.
    // An ACP agent picks its own model, so no catalog entry speaks for it.
    let image_input = crate::use_thread_with(id, |thread, snapshot| {
        if thread.backend == CodingBackend::Acp {
            return None;
        }
        Selected::of(snapshot, thread)
            .model
            .and_then(|m| m.image_input)
    })()
    .flatten();
    // Asked as the user begins to type a command.
    let command = use_memo(move || typed_text.read().trim_start().starts_with('/'));
    let unchanged = use_resource(move || async move {
        if !command() {
            return Unchanged::default();
        }
        unchanged_skills(state, id).await
    });
    // Only handlers read what is typed here: a keystroke re-renders the field
    // and the parts that show the draft, never the whole composer.
    let submit = use_callback(move |()| {
        // A slash command runs instead of sending; anything else is a message.
        // A failed send restores what was typed, so `//new` stays escaped.
        let typed = typed_text().trim().to_owned();
        let skills = {
            let snapshot = state.data.peek();
            snapshot
                .thread(id)
                .map(|thread| {
                    let unchanged = unchanged.peek().clone().unwrap_or_default();
                    crate::slash::skills(thread, &snapshot, &unchanged)
                })
                .unwrap_or_default()
        };
        let text = match crate::slash::parse(&typed, &skills) {
            Ok(crate::slash::Typed::Send(text)) => text,
            Ok(crate::slash::Typed::Run(crate::slash::Slash::Attach(path))) => {
                command_error.set(None);
                attachment_error.set(None);
                let mut reading = reading_files;
                reading.set(true);
                typed_text.set(String::new());
                spawn(async move {
                    if let Err(report) =
                        attach::attach_paths(id, draft, vec![path], image_input).await
                    {
                        crate::error::record("attach", &report);
                        typed_text.set(typed);
                        attachment_error.set(Some(report));
                    }
                    reading.set(false);
                });
                return;
            }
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
                        crate::slash::run(state, command, move || {
                            let since = typed_text.peek().clone();
                            typed_text.set(if since.is_empty() {
                                typed
                            } else {
                                format!("{typed}\n{since}")
                            });
                        });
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
            *sent.write() += 1;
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
            *sent.write() += 1;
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
    });
    rsx! { div { class: "a206-composer",
        div { class: "a206-composer-inner",
            ondragover: move |event: DragEvent| event.prevent_default(),
            ondrop: move |event: DragEvent| {
                event.prevent_default();
                let files = dioxus::html::HasFileData::files(&**event);
                if files.is_empty() || running || reading_files() { return; }
                let mut reading = reading_files;
                reading.set(true);
                attachment_error.set(None);
                spawn(async move {
                    if let Err(report) = attach::attach_dropped(id, draft, files, image_input).await {
                        crate::error::record("attach", &report);
                        attachment_error.set(Some(report));
                    }
                    reading.set(false);
                });
            },
        Card { as_: CardTag::Div, variant: CardVariant::Elevated, class: "a206-compose-surface", role: "group", aria_label: "Message composer",
            SlashSuggestions { thread: id, draft: typed_text, unchanged }
            PathSuggestions { thread: id, draft, image_input, running, reading: reading_files, error: attachment_error }
            if let Some(report) = command_error() { crate::error::ErrorNotice { report, title: "Command not run".to_string(), dismiss: move |_| command_error.set(None) } }
            div { class: "a206-compose-entry", onkeydown: move |event: KeyboardEvent| {
                if event.key() == Key::Enter && !event.is_composing() && !event.modifiers().shift() { event.prevent_default(); submit(()); }
                // Tab completes a command once; with nothing left to add it moves focus as usual.
                else if event.key() == Key::Tab && !event.modifiers().shift()
                    && let Some(completion) = completions_now(state, id, &typed_text(), unchanged).into_iter().next().filter(|c| c.text != typed_text()) {
                    event.prevent_default();
                    typed_text.set(completion.text);
                }
            },
                Textarea { class: "a206-compose-input", aria_label: "Message your agent", rows: "1", autosize: true,
                    placeholder: if has_model { "Describe what you'd like to do… (/ for commands, @ for files)" } else if switched { "Choose one of this provider's models to send… (/ for commands)" } else { "Choose a model to start… (/ for commands)" },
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
                    FolderButton { thread: id, draft, image_input, running, reading: reading_files, error: attachment_error }
                    RunSettings { thread: thread.clone(), running, switching }
                }
                div { class: "a206-compose-widgets",
                    usage::UsageWidgets { thread: thread.clone() }
                    IconButton {
                        icon: IconName::Edit,
                        label: name!("Edit mode prompts"),
                        title: "Edit mode prompts",
                        aria_haspopup: "dialog",
                        size: ButtonSize::Sm,
                        variant: ButtonVariant::Ghost,
                        onclick: move |_| {
                            if let Some(overlays) = try_consume_context::<crate::overlays::Overlays>() {
                                overlays.open_mode_prompts();
                            } else {
                                state.navigator.push(Route::Prompts {});
                            }
                        },
                    }
                    if steerable { SteerButton { text: typed_text, submit } }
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
                    PrimaryButton { draft, running, has_model, reading: reading_files, submit,
                        stop: move |()| dispatch(state, Command::CancelRun { thread: id }) }
                }
            }
        }
        }
    } }
}

/// Send, or Run for a typed command, or Stop while a response runs. Its own
/// component, since what it offers follows every keystroke.
#[component]
fn PrimaryButton(
    draft: Draft,
    running: bool,
    has_model: bool,
    reading: Signal<bool>,
    submit: Callback<()>,
    stop: Callback<()>,
) -> Element {
    // A command needs no model; Send runs it (or says why it cannot run). A
    // skill is a message like any other.
    let typed_command = !matches!(
        crate::slash::parse(draft.text.read().trim(), &Skills::default()),
        Ok(crate::slash::Typed::Send(_))
    );
    let primary = primary(running, typed_command);
    let can_send = running || typed_command || (has_model && !reading() && !draft.is_empty());
    rsx! { IconButton { icon: if primary == Primary::Stop { IconName::Stop } else { IconName::ArrowUp },
        label: match primary { Primary::Stop => name!("Stop response"), Primary::Run => name!("Run command"), Primary::Send => name!("Send message") },
        title: match primary { Primary::Stop => "Stop response", Primary::Run => "Run command · Enter", Primary::Send => "Send · Enter (Shift+Enter for a new line)" },
        class: "a206-compose-send", size: ButtonSize::Sm, variant: ButtonVariant::Primary,
        availability: Availability::enabled_when(can_send),
        onclick: move |_| if primary == Primary::Stop { stop(()) } else { submit(()) }
    } }
}

/// Adds what is typed to the running response.
#[component]
fn SteerButton(text: Signal<String>, submit: Callback<()>) -> Element {
    rsx! { IconButton { icon: IconName::Send, label: name!("Add to the running response"),
        title: "Add to the running response · Enter",
        size: ButtonSize::Sm, variant: ButtonVariant::Ghost,
        availability: Availability::enabled_when(!text.read().trim().is_empty()),
        onclick: move |_| submit(()),
    } }
}

/// Which skills approved for conversation `id` the gateway still loads.
async fn unchanged_skills(state: State, id: uuid::Uuid) -> Unchanged {
    let questions = {
        let snapshot = state.data.peek();
        let thread = snapshot.thread(id);
        thread.map(|thread| Unchanged::questions(thread, &snapshot))
    };
    let mut unchanged = Unchanged::default();
    for question in questions.unwrap_or_default() {
        match crate::call(question.clone()).await {
            Ok(answer) => unchanged.keep(&question, answer),
            // They count as they were approved.
            Err(report) => crate::error::record("slash_skills", &report),
        }
    }
    unchanged
}

/// How `draft` can go on in `thread`.
fn completions(
    draft: &str,
    thread: &Thread,
    snapshot: &Snapshot,
    unchanged: Resource<Unchanged>,
) -> Vec<crate::slash::Completion> {
    let unchanged = unchanged.read().clone().unwrap_or_default();
    let skills = crate::slash::skills(thread, snapshot, &unchanged);
    crate::slash::completions(draft, thread, snapshot, &skills)
}

/// How `draft` can go on in conversation `id`, as the gateway last reported it.
fn completions_now(
    state: State,
    id: uuid::Uuid,
    draft: &str,
    unchanged: Resource<Unchanged>,
) -> Vec<crate::slash::Completion> {
    let snapshot = state.data.peek();
    snapshot
        .thread(id)
        .map(|thread| completions(draft, thread, &snapshot, unchanged))
        .unwrap_or_default()
}

/// Slash commands matching what is typed, then what a command can take;
/// choosing one completes it.
#[component]
fn SlashSuggestions(
    thread: uuid::Uuid,
    draft: Signal<String>,
    unchanged: Resource<Unchanged>,
) -> Element {
    let found = crate::use_thread_with(thread, move |thread, snapshot| {
        completions(&draft.read(), thread, snapshot, unchanged)
    });
    let found = found().unwrap_or_default();
    if found.is_empty() {
        return rsx! {};
    }
    rsx! { List { class: "a206-slash-commands", aria_label: "Commands · Tab completes the first",
        for (text, label, about) in found.into_iter().map(|found| (found.text, found.label, found.about)) {
            ListItem { key: "{text}", headline: rsx! { "{label}" },
                supporting: (!about.is_empty()).then(|| rsx! { "{about}" }),
                action: ListAction::Button(EventHandler::new(move |_| draft.set(text.clone()))) }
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
fn RunSettings(thread: Thread, running: bool, switching: model_selector::Switching) -> Element {
    let state = use_context::<State>();
    let id = thread.id;
    let mode_value = crate::use_thread(id, |t| t.mode.label().to_owned());
    // An unset effort shows as the "Auto effort" choice.
    let effort_value = crate::use_thread(id, |t| t.effort.clone().unwrap_or_default());
    let efforts = crate::use_thread_with(id, |thread, snapshot| {
        if thread.backend == CodingBackend::Acp {
            return Vec::new();
        }
        Selected::of(snapshot, thread)
            .model
            .map(|m| m.reasoning_efforts.clone())
            .unwrap_or_default()
    })()
    .unwrap_or_default();
    let effort_options: Vec<_> = if efforts.is_empty() {
        vec![]
    } else {
        std::iter::once(SelectChoice::new("", "Auto effort"))
            .chain(efforts.into_iter().map(|v| {
                // `none` turns reasoning off where the API can.
                let label = if v == "none" {
                    "No reasoning".to_owned()
                } else {
                    v.clone()
                };
                SelectChoice::new(v, label)
            }))
            .collect()
    };
    // Approval modes shape the native run engine's asking; other backends
    // decide within the grants themselves.
    let native = crate::use_thread(id, |t| t.backend == CodingBackend::Native)().unwrap_or(false);
    let approval_value = crate::use_thread(id, |t| t.approval_mode.label().to_owned());
    let availability = Availability::enabled_when(!running);
    let selected_model = thread.model.clone();
    let allowed_for_mode = thread.subagent_models.clone();
    rsx! {
        Select { class: "a206-compose-select a206-mode-select", label: name!("Agent mode"), value: ReadSignal::from(mode_value), availability: availability.clone(),
            options: a206_core::Mode::ALL.into_iter().map(|m| SelectChoice::new(m.label(), m.label())).collect(),
            onchange: move |value: String| { if let Some(mode) = a206_core::Mode::ALL.into_iter().find(|m| m.label() == value) { dispatch(state, Command::ConfigureThread { id, mode, model: selected_model.clone(), subagent_models: allowed_for_mode.clone() }); } }
        }
        // An ACP agent is a provider too, and uses its own model under the
        // vendor's sign-in.
        model_selector::ModelSelector { id, model: thread.model.clone(),
            agent: (thread.backend == CodingBackend::Acp).then(|| thread.acp_agent.clone()).flatten(),
            agents_offered: thread.parent.is_none() && thread.chat.is_none(),
            backend_fixed: thread.parent.is_some(),
            availability: availability.clone(), switching }
        if native {
            // Changing it during a run is fine: waiting requests the new mode
            // no longer asks for run at once (AUTH-037).
            Select { class: "a206-compose-select a206-approval-select", label: name!("Approvals"), value: ReadSignal::from(approval_value),
                title: "How often this conversation asks before using tools",
                options: ApprovalMode::ALL.into_iter().map(|m| SelectChoice::new(m.label(), m.label()).describe(m.describe())).collect(),
                onchange: move |value: String| { if let Some(mode) = ApprovalMode::ALL.into_iter().find(|m| m.label() == value) { dispatch(state, Command::SetApprovalMode { thread: id, mode }); } }
            }
        }
        if !effort_options.is_empty() {
            Select { class: "a206-compose-select a206-effort-select", label: name!("Reasoning effort"), value: ReadSignal::from(effort_value),
                options: effort_options, placeholder: "Reasoning effort", title: "Reasoning effort", availability,
                onchange: move |effort: String| dispatch(state, Command::SetEffort { thread: id, effort: (!effort.is_empty()).then_some(effort) })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::Mode;
    use uuid::Uuid;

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

    /// What is left of `typed` in the one conversation of `snapshot` once
    /// `button` was clicked, and the page then. The gateway answers as
    /// `answer` does.
    fn after(
        snapshot: Snapshot,
        typed: &str,
        button: &str,
        answer: impl Fn(&Command) -> Option<Reply> + 'static,
    ) -> (String, String) {
        let id = snapshot.threads[0].id;
        let path = format!("/conversations/{id}");
        let mut app = crate::route::tests::Live::app_answering(&path, snapshot, answer);
        app.type_into("a206-compose-input", typed);
        app.work();
        app.click_named(button);
        app.work();
        let mut left = String::new();
        app.share::<Drafts>(|drafts| left.clone_from(&drafts.of(id).text.peek()));
        (left, app.html())
    }

    fn with_a_conversation() -> Snapshot {
        let mut snapshot = crate::empty_snapshot();
        let thread = Thread::new(Uuid::new_v4().to_string(), Mode::Chat);
        snapshot.threads.push(thread);
        snapshot
    }

    #[test]
    fn a_command_the_gateway_refuses_is_given_back() {
        let typed = format!("/every 30s {}", Uuid::new_v4());
        let refused = |command: &Command| {
            matches!(command, Command::ScheduleJob { .. }).then(|| {
                let why = Uuid::new_v4().to_string();
                Reply::Error(ErrorReport::new(ErrorKind::InvalidRequest, why))
            })
        };
        let taken =
            |command: &Command| matches!(command, Command::ScheduleJob { .. }).then_some(Reply::Ok);
        let run = "Run command";
        assert_eq!(after(with_a_conversation(), &typed, run, refused).0, typed);
        assert_eq!(after(with_a_conversation(), &typed, run, taken).0, "");
    }

    #[test]
    fn a_skill_that_changed_is_not_called_for() {
        let skill = Uuid::new_v4().to_string();
        let mut snapshot = with_a_conversation();
        snapshot.threads[0].model = Some(a206_core::ModelKey {
            provider: Uuid::new_v4(),
            model: Uuid::new_v4().to_string(),
        });
        let approved = &mut snapshot.settings.enabled_skills;
        approved.insert(skill.clone(), Uuid::new_v4().to_string());
        snapshot.plugins.push(a206_core::PluginSummary {
            id: crate::slash::SKILLS_EXTENSION.to_owned(),
            name: Uuid::new_v4().to_string(),
            description: String::new(),
            capabilities: Default::default(),
            granted: Default::default(),
            enabled: true,
            version: String::new(),
            tools: vec![],
            panels: vec![],
            triggers: vec![],
            hooks: vec![],
            hosts: vec![],
            source: Default::default(),
        });
        // Pasted with a space before it.
        let typed = format!(" /{skill} {}", Uuid::new_v4());
        let listed = move |command: &Command| {
            matches!(command, Command::Skills).then(|| {
                Reply::Skills(vec![a206_core::SkillSummary {
                    name: skill.clone(),
                    changed: true,
                    ..Default::default()
                }])
            })
        };
        let (left, page) = after(snapshot, &typed, "Send message", listed);
        assert_eq!(left, typed);
        assert!(page.contains("changed since it was approved"), "{page}");
    }

    #[test]
    fn the_composer_offers_approval_modes_for_native_runs_only() {
        let mut snapshot = crate::empty_snapshot();
        let mut thread = Thread::new("Approvals".into(), Mode::Code);
        thread.approval_mode = ApprovalMode::AutoCommands;
        let id = thread.id;
        snapshot.threads.push(thread.clone());
        let html = crate::route::tests::Live::app(&format!("/conversations/{id}"), snapshot).html();
        assert!(html.contains("a206-approval-select"), "{html}");
        assert!(html.contains(ApprovalMode::AutoCommands.label()));
        // Other backends decide within the grants themselves.
        let mut snapshot = crate::empty_snapshot();
        thread.backend = CodingBackend::ALL
            .into_iter()
            .find(|b| *b != CodingBackend::Native)
            .unwrap();
        snapshot.threads.push(thread);
        let html = crate::route::tests::Live::app(&format!("/conversations/{id}"), snapshot).html();
        assert!(!html.contains("a206-approval-select"));
    }

    #[test]
    fn composer_toolbar_controls_use_unique_icons() {
        let mut snapshot = crate::empty_snapshot();
        let provider_id = Uuid::new_v4();
        let model_id = format!("m-{}", Uuid::new_v4().simple());
        snapshot.settings.providers.push(a206_core::ProviderConfig {
            id: provider_id,
            label: "Test provider".into(),
            base_url: "https://example.invalid/v1".into(),
            credential: None,
            api: Default::default(),
            shared: false,
        });
        snapshot.catalogs.push(a206_core::Catalog {
            provider: provider_id,
            source: "api".into(),
            fetched_at: 1,
            expires_at: u64::MAX,
            models: vec![a206_core::ModelInfo {
                key: a206_core::ModelKey {
                    provider: provider_id,
                    model: model_id.clone(),
                },
                name: model_id.clone(),
                context_limit: Some(128_000),
                output_limit: None,
                input_cost_per_token: None,
                output_cost_per_token: None,
                reasoning: None,
                reasoning_efforts: vec![],
                reasoning_object: false,
                image_input: Some(true),
            }],
            balance: None,
            balance_currency: None,
            token_balance: None,
        });
        let mut thread = Thread::new("Toolbar icons".into(), Mode::Chat);
        thread.model = Some(a206_core::ModelKey {
            provider: provider_id,
            model: model_id,
        });
        let id = thread.id;
        snapshot.threads.push(thread);
        let app = crate::route::tests::Live::app(&format!("/conversations/{id}"), snapshot);
        let html = app.html();
        let toolbar = html
            .split("class=\"a206-compose-toolbar\"")
            .nth(1)
            .expect("composer toolbar");
        // Extract inner SVG path markup for every icon button in the toolbar
        // (ignoring select chevrons inside fc-select triggers).
        let mut seen_icons = std::collections::HashSet::new();
        let mut count = 0usize;
        for chunk in toolbar.split("<button").skip(1) {
            let button = chunk.split("</button>").next().unwrap_or("");
            if button.contains("fc-select") || !button.contains("<svg") {
                continue;
            }
            let inner = button
                .split("<svg")
                .nth(1)
                .and_then(|s| s.split_once('>'))
                .and_then(|(_, rest)| rest.split("</svg>").next())
                .expect("svg inner markup");
            assert!(
                seen_icons.insert(inner.to_owned()),
                "duplicate icon SVG in composer toolbar button: {button}"
            );
            count += 1;
        }
        assert!(
            count >= 4,
            "expected at least 4 icon buttons in composer toolbar, found {count}: {toolbar}"
        );
    }
}
