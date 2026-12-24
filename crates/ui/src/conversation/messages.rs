//! A conversation's transcript: its messages, what waits on the user, the
//! plan and the running response's status.
use a206_core::words::bytes;
use a206_core::{
    Command, CompactionTrigger, ErrorKind, ErrorReport, ImageAttachment, Message, PlanStatus,
    PlanStep, Reply, Role, RunState, Thread,
};
use dioxus::html::geometry::PixelsVector2D;
use fc_dioxus::prelude::*;
use uuid::Uuid;

/// Everything above the composer. `running` includes a send this
/// conversation's composer is still waiting on.
#[component]
pub(super) fn Transcript(thread: Thread, target: Option<Uuid>, running: bool) -> Element {
    let id = thread.id;
    let follow = use_follow(&thread, target, running);
    let overlays = crate::overlays::Overlays::listener();
    let tasks = try_consume_context::<crate::tasks::Tasks>();
    let navigator = use_navigator();
    let has_providers = crate::use_snapshot(|s| !s.settings.providers.is_empty());
    let needs_provider = thread.model.is_none()
        && thread.backend != a206_core::CodingBackend::Acp
        && !has_providers();
    rsx! { div { class: "a206-messages",
        onmounted: move |event: MountedEvent| follow.mounted(event.data()),
        onscroll: move |event: ScrollEvent| follow.scrolled(&event),
        div { class: "a206-messages-inner",
        if thread.messages.is_empty() {
            Card { variant: CardVariant::Feature, class: "a206-chat-welcome",
                EmptyState { compact: true, title: rsx! { "New conversation" },
                    body: rsx! {
                        if thread.model.is_some() || thread.backend == a206_core::CodingBackend::Acp {
                            "Write a message to begin."
                        } else if needs_provider {
                            "Connect a model provider first to choose a model and start chatting."
                        } else {
                            "Choose a provider and a model below to start chatting."
                        }
                    },
                    actions: needs_provider.then(|| rsx! {
                        Cluster {
                            Button {
                                variant: ButtonVariant::Primary,
                                size: ButtonSize::Sm,
                                onclick: move |_| {
                                    if let Some(overlays) = overlays {
                                        overlays.open_settings(crate::overlays::SettingsSection::Connections);
                                    } else {
                                        navigator.push(crate::route::Route::Providers {});
                                    }
                                },
                                "Add a connection"
                            }
                            if let Some(tasks) = tasks {
                                Button {
                                    variant: ButtonVariant::Secondary,
                                    size: ButtonSize::Sm,
                                    onclick: move |_| crate::tasks::open(Some(tasks), crate::tasks::Task::GetStarted),
                                    "Get started"
                                }
                            }
                        }
                    }),
                }
                if !needs_provider {
                    StartingCommands { thread: id }
                }
            }
        } else {
            Chat { label: name!("Messages"), ChatGroup {
                for (message, ran) in thread.messages.iter().zip(super::timing::turn_ends(&thread.messages)) {
                    ChatMessage { key: "{message.id}", message: message.clone(), linked: target == Some(message.id),
                        live: reasoning_live(&thread, message, running), streaming: streaming(&thread, message, running), ran }
                }
            } }
        }
        for request in &thread.approvals { crate::tools::PendingApproval { key: "{request.id}", thread: id, request: request.clone() } }
        for question in &thread.prompts { crate::prompts::PendingPrompt { key: "{question.id}", thread: id, question: question.clone() } }
        for request in &thread.folder_requests { crate::folders::PendingFolderRequest { key: "{request.id}", thread: id, request: request.clone() } }
        if !thread.plan.is_empty() { ThreadPlan { plan: thread.plan.clone() } }
        if running { {
            let (state, label) = run_status(&thread);
            // The gateway's step while it is not paused; else the pause.
            let step = (!thread.held && !thread.paused).then(|| super::timing::current_step(&thread)).flatten();
            let label = step.as_ref().map_or(label, |step| step.label.clone());
            let run = super::timing::run_started(&thread);
            rsx! { AgentStatus { state, label: rsx! { "{label}" },
                meta: (step.is_some() || run.is_some()).then(|| rsx! { super::timing::RunClock { step, run } }) } }
        } }
        if let Some(report) = thread.error.clone().filter(|_| !running && thread.state == RunState::Failed) {
            crate::error::ErrorNotice { report, title: "Run failed".to_string() }
        }
        }
    } }
}

/// Keeps the transcript at its newest content while the reader is at the
/// end: a new message, a streamed token, an approval or the status line
/// scrolls it into view. Scrolling up to read stops following until the
/// reader returns to the end; opening a linked message does not follow.
#[derive(Clone, Copy)]
struct Follow {
    /// The reader is at the end, so growth scrolls with it.
    pinned: Signal<bool>,
    node: Signal<Option<std::rc::Rc<MountedData>>>,
}
impl Follow {
    fn mounted(mut self, node: std::rc::Rc<MountedData>) {
        self.node.set(Some(node));
        self.to_end();
    }
    fn scrolled(mut self, event: &ScrollEvent) {
        let end = f64::from(event.scroll_height() - event.client_height());
        // A pixel of slack: fractional scroll positions never quite reach the end.
        let at_end = event.scroll_top() >= end - 1.0;
        if *self.pinned.peek() != at_end {
            self.pinned.set(at_end);
        }
    }
    /// Scrolls to the end if the reader is there.
    fn to_end(self) {
        if !*self.pinned.peek() {
            return;
        }
        let Some(node) = self.node.peek().clone() else {
            return;
        };
        spawn(async move {
            // Measured, not a huge constant: browsers do not all clamp an
            // out-of-range offset to the end.
            match node.get_scroll_size().await {
                Ok(size) => {
                    if let Err(error) = node
                        .scroll(
                            PixelsVector2D::new(0.0, size.height),
                            ScrollBehavior::Instant,
                        )
                        .await
                    {
                        unscrollable(&error);
                    }
                }
                Err(error) => unscrollable(&error),
            }
        });
    }
}

/// The terminal renderer cannot scroll; it shows the end itself.
fn unscrollable(error: &MountedError) {
    if !matches!(error, MountedError::NotSupported) {
        tracing::warn!(
            error = error as &dyn std::error::Error,
            "could not follow the transcript to its end"
        );
    }
}

/// What, when it changes, grows the transcript's end.
#[derive(Clone, Copy, PartialEq)]
struct Growth {
    messages: usize,
    last: usize,
    waiting: usize,
    plan: usize,
    running: bool,
}
impl Growth {
    fn of(thread: &Thread, running: bool) -> Self {
        Self {
            messages: thread.messages.len(),
            last: thread.messages.last().map_or(0, |last| {
                last.text.len()
                    + last.reasoning.len()
                    + last.tool_calls.len()
                    + last
                        .tool_calls
                        .iter()
                        .filter(|call| call.output.is_some())
                        .count()
            }),
            waiting: thread.approvals.len() + thread.prompts.len() + thread.folder_requests.len(),
            plan: thread.plan.len(),
            running,
        }
    }
}

fn use_follow(thread: &Thread, target: Option<Uuid>, running: bool) -> Follow {
    let follow = Follow {
        pinned: use_signal(|| target.is_none()),
        node: use_signal(|| None),
    };
    let id = thread.id;
    // Another conversation, or a link to a message in this one, starts over.
    use_effect(use_reactive!(|id, target| {
        let _ = id;
        let mut pinned = follow.pinned;
        pinned.set(target.is_none());
        follow.to_end();
    }));
    // A message the reader sends from this conversation's composer brings
    // them back to the end. Counted at the composer, not read from the
    // snapshot: a poll may first show the send with its reply, and a
    // conversation can end in a user message nobody just sent.
    let sends = try_use_context::<super::Drafts>().map(|drafts| drafts.of(id).sent);
    let mut seen = use_signal(|| None::<(Uuid, u64)>);
    use_effect(use_reactive!(|id, sends| {
        let count = sends.map_or(0, |sends| *sends.read());
        let before = seen.peek().to_owned();
        seen.set(Some((id, count)));
        if sent_again(before, id, count) {
            let mut pinned = follow.pinned;
            pinned.set(true);
            follow.to_end();
        }
    }));
    let growth = Growth::of(thread, running);
    use_effect(use_reactive!(|growth| {
        let _ = growth;
        follow.to_end();
    }));
    follow
}

/// Whether the composer sent again since the transcript last counted: never
/// on first sight of a conversation, which opening one (or a link into it)
/// is not.
fn sent_again(before: Option<(Uuid, u64)>, id: Uuid, count: u64) -> bool {
    before.is_some_and(|(was, counted)| was == id && count > counted)
}

/// Commands that set a new conversation up, offered before its first
/// message while its composer is empty; choosing one puts it there to
/// finish. Once something is typed they step aside rather than replace it.
#[component]
fn StartingCommands(thread: Uuid) -> Element {
    let draft = try_use_context::<super::Drafts>().map(|drafts| drafts.of(thread).text);
    // Changes only when the draft empties or fills, not with each key.
    let empty = use_memo(move || draft.is_none_or(|text| text.read().is_empty()));
    if !empty() {
        return rsx! {};
    }
    let commands = STARTING.iter().filter_map(|name| {
        crate::slash::COMMANDS
            .iter()
            .find(|spec| spec.name == *name)
    });
    rsx! {
        Suggestions { label: name!("Commands to set this conversation up"), grid: true,
            for spec in commands.copied() {
                Suggestion { key: "{spec.name}", hint: rsx! { "{spec.about}" },
                    onclick: move |_| {
                        if let Some(mut text) = draft && text.peek().is_empty() {
                            text.set(spec.completion());
                        }
                    },
                    "{spec.usage()}"
                }
            }
        }
    }
}

/// The slash commands that matter before a conversation's first message.
const STARTING: [&str; 4] = ["mode", "model", "effort", "every"];

/// One message. `linked` scrolls to and marks it; `live` while its reasoning
/// is still streaming; `streaming` while the running reply is still writing
/// it; `ran`, in milliseconds, when it ends a finished run.
#[component]
fn ChatMessage(
    message: Message,
    linked: bool,
    live: bool,
    streaming: bool,
    ran: Option<u64>,
) -> Element {
    let role = match message.role {
        Role::User => MessageRole::User,
        Role::Assistant => MessageRole::Assistant,
        Role::System => MessageRole::System,
        Role::Tool => MessageRole::Tool,
    };
    let author = match (&message.role, &message.compaction) {
        (_, Some(_)) => "Summary of earlier messages",
        (Role::User, _) => "You",
        (Role::Assistant, _) => message.backend.label(),
        (Role::System, _) => "System",
        (Role::Tool, _) => "Tool",
    };
    let state = if streaming {
        Lifecycle::Streaming
    } else {
        Lifecycle::Complete
    };
    let record = Record {
        id: fc_dioxus::core::id::Id::try_from(format!("message-{}", message.id)).ok(),
        state: Some(state),
        ts: sent_at(message.at).map(|sent| sent.at),
        ..Record::default()
    };
    let text = message.text.clone();
    rsx! { fc_dioxus::prelude::Message { role, state, record, sent: sent_at(message.at),
        author: rsx! {
            Cluster { tag: HtmlTag::Span, Avatar { name: author.to_owned(), alt: Alt::Decorative, size: AvatarSize::Xs, neutral: message.role != Role::Assistant } "{author}" }
        },
        actions: (!streaming && !message.text.is_empty()).then(|| rsx! { CopyAction { text } }),
        if let Some(compaction) = &message.compaction {
            Badge { tone: BadgeTone::Accent,
                {format!("{} {} earlier messages", match compaction.trigger { CompactionTrigger::Automatic => "Automatically summarized", CompactionTrigger::Manual => "Summarized" }, compaction.messages)}
            }
        }
        if linked {
            span { onmounted: move |mounted: MountedEvent| async move { reveal(mounted).await },
                Badge { tone: BadgeTone::Accent, Icon { name: IconName::Search, size: IconSize::Sm } "Linked message" }
            }
        }
        if !message.reasoning.is_empty() {
            MessagePart { MessageReasoning { message: message.clone(), live } }
        }
        if !message.text.is_empty() || message.reasoning.is_empty() {
            MessagePart {
                match message.role {
                    // What a person typed shows as typed.
                    Role::User => rsx! { p { class: "a206-message-text", "{message.text}" } },
                    // Prose spaces the blocks; the part's own column would not.
                    Role::Assistant | Role::System | Role::Tool => rsx! { Prose { super::markdown::Markdown { source: message.text.clone() } } },
                }
            }
        }
        if !message.images.is_empty() {
            MessagePart { div { class: "a206-message-images",
                for image in &message.images { MessageImage { key: "{image.digest}", image: image.clone() } }
            } }
        }
        if !message.attachments.is_empty() {
            MessagePart { Cluster {
                for file in &message.attachments { Badge { title: file.path.as_ref().map(|path| path.path.clone()).unwrap_or_default(),
                    Icon { name: super::composer::attachment_icon(file), size: IconSize::Sm } {super::composer::attachment_label(file)} } }
            } }
        }
        for call in &message.tool_calls { MessagePart { key: "{call.id}", crate::tools::ToolTrace { call: call.clone() } } }
        if let Some(note) = message.timing.as_ref().filter(|_| message.role == Role::Assistant).and_then(super::timing::reply_note) {
            MessagePart { Text { tone: TextTone::Muted, type_role: TypeRole::BodySmall, "{note}" } }
        }
        if let Some(ran) = ran {
            MessagePart { Text { tone: TextTone::Muted, type_role: TypeRole::BodySmall, {format!("Ran for {}", super::timing::duration(ran))} } }
        }
    } }
}

/// When a message was written, in the local time zone; `None` for messages
/// recorded without a time. A message from another day names its date.
fn sent_at(at: u64) -> Option<SentAt> {
    let seconds = i64::try_from(at).ok().filter(|seconds| *seconds > 0)?;
    let zone = jiff::tz::TimeZone::system();
    let local = jiff::Timestamp::from_second(seconds)
        .ok()?
        .to_zoned(zone.clone());
    let today = jiff::Timestamp::now().to_zoned(zone).date();
    Some(SentAt {
        at: fc_dioxus::core::attrs::Timestamp::from_epoch_millis(at.saturating_mul(1000)),
        display: sent_display(&local, today),
    })
}
/// "14:05" today, "Dec 12, 14:05" this year, "Dec 12 2025, 14:05" before.
fn sent_display(local: &jiff::Zoned, today: jiff::civil::Date) -> String {
    let format = if local.date() == today {
        "%H:%M"
    } else if local.year() == today.year() {
        "%b %-d, %H:%M"
    } else {
        "%b %-d %Y, %H:%M"
    };
    local.strftime(format).to_string()
}

/// Puts `text` on the clipboard: the browser's in the web client, the
/// system's natively (WebKit withholds the web clipboard from the desktop
/// app's custom origin). Says whether it worked; a failure is logged.
#[cfg(target_arch = "wasm32")]
async fn copy_text(text: &str) -> bool {
    match fc_dioxus::core::platform::DomBridge.copy_text(text).await {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(
                error = &error as &dyn std::error::Error,
                "could not copy a message"
            );
            false
        }
    }
}
#[cfg(not(target_arch = "wasm32"))]
async fn copy_text(text: &str) -> bool {
    use std::sync::{Mutex, OnceLock};
    // Kept for the process: on Linux the clipboard's contents are served by
    // the instance that set them, and would go with it.
    static CLIPBOARD: OnceLock<Mutex<Option<arboard::Clipboard>>> = OnceLock::new();
    let cell = CLIPBOARD.get_or_init(|| Mutex::new(None));
    let mut held = cell
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let result = match held.as_mut() {
        Some(clipboard) => clipboard.set_text(text),
        None => arboard::Clipboard::new().and_then(|mut clipboard| {
            let set = clipboard.set_text(text);
            *held = Some(clipboard);
            set
        }),
    };
    match result {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(
                error = &error as &dyn std::error::Error,
                "could not copy a message"
            );
            false
        }
    }
}

/// Copies a message's Markdown, saying whether it worked.
#[component]
fn CopyAction(text: String) -> Element {
    let mut copied = use_signal(|| None::<bool>);
    let copy = move |_| {
        let text = text.clone();
        async move {
            copied.set(Some(copy_text(&text).await));
        }
    };
    let (icon, label) = match copied() {
        Some(true) => (IconName::Check, name!("Copied")),
        Some(false) => (
            IconName::Warning,
            name!("Copying is not available here; select the text instead"),
        ),
        None => (IconName::Copy, name!("Copy message")),
    };
    rsx! { MessageAction { icon_label: label, onclick: copy, Icon { name: icon, size: IconSize::Sm } } }
}

/// Scrolls a linked message into view where the renderer can scroll.
async fn reveal(mounted: MountedEvent) {
    match mounted.data().scroll_to(ScrollBehavior::Instant).await {
        Ok(()) => {}
        // The terminal renderer cannot scroll an element into view; the
        // message is still marked.
        Err(MountedError::NotSupported) => {}
        Err(error) => {
            tracing::warn!(
                error = &error as &dyn std::error::Error,
                "could not scroll to the linked message"
            );
        }
    }
}

/// The activity line under a running conversation.
pub(crate) fn run_status(thread: &Thread) -> (Lifecycle, String) {
    match (thread.held, thread.paused) {
        (true, true) => (Lifecycle::Queued, "Paused before its next step".into()),
        (true, false) => (
            Lifecycle::Queued,
            "Waiting: a conversation that delegated this one is paused".into(),
        ),
        (false, true) => (Lifecycle::Running, "Pausing after this step…".into()),
        (false, false) => (
            Lifecycle::Running,
            thread
                .backend_activity
                .clone()
                .unwrap_or_else(|| format!("{} is working…", thread.backend.label())),
        ),
    }
}

/// The checklist the conversation's models keep with `plan_update`.
#[component]
fn ThreadPlan(plan: Vec<PlanStep>) -> Element {
    let done = plan
        .iter()
        .filter(|step| step.status == PlanStatus::Done)
        .count();
    let total = plan.len();
    rsx! { Card { as_: CardTag::Section, class: "a206-plan", aria_label: "Plan",
        Cluster {
            strong { "Plan" }
            Text { tag: HtmlTag::Span, tone: TextTone::Muted, {format!("{done} of {total} done")} }
        }
        Progress { label: name!("Plan steps done"), value: ProgressValue::Of { value: done as f64, max: total as f64 } }
        ol { class: "a206-plan-steps",
            for (index, step) in plan.iter().enumerate() {
                Cluster { key: "{index}", tag: HtmlTag::Li,
                    Badge { tone: match step.status { PlanStatus::Done => BadgeTone::Success, PlanStatus::InProgress => BadgeTone::Accent, PlanStatus::Pending => BadgeTone::Neutral },
                        if step.status == PlanStatus::Done { Icon { name: IconName::Check, size: IconSize::Sm } }
                        "{step.status.label()}"
                    }
                    span { "{step.text}" }
                }
            }
        }
    } }
}

/// An attached image, read from the gateway when shown.
#[component]
fn MessageImage(image: ImageAttachment) -> Element {
    let digest = image.digest.clone();
    let data = use_resource(move || {
        let digest = digest.clone();
        async move { crate::call(Command::ReadImage { digest }).await }
    });
    let alt = AccessibleName::try_from(image.name.as_str())
        .unwrap_or_else(|_| AccessibleName::from_checked_literal("Attached image"));
    let src = match &*data.read() {
        Some(Ok(Reply::ImageData(bytes))) => {
            use base64::Engine;
            Some(Ok(format!(
                "data:{};base64,{}",
                image.media_type.mime(),
                base64::engine::general_purpose::STANDARD.encode(bytes)
            )))
        }
        Some(Ok(_)) => Some(Err(ErrorReport::new(
            ErrorKind::Protocol,
            "Unexpected response to an image request",
        ))),
        Some(Err(report)) => Some(Err(report.clone())),
        None => None,
    };
    rsx! {
        figure { class: "a206-message-image",
            match src {
                Some(Ok(src)) => rsx! { CardMedia { alt: Alt::Text(alt), src } },
                Some(Err(report)) => rsx! { crate::error::ErrorNotice { report, title: format!("Image {} not shown", image.name) } },
                None => rsx! { CardMedia { alt: Alt::Text(alt) } },
            }
            figcaption { "{image.name} · {bytes(image.size)}" }
        }
    }
}

/// The running reply is still writing its newest assistant message. A
/// message that asked for tools is finished: the run writes its calls only
/// once the text is done, and may then wait on an approval or a question.
fn streaming(thread: &Thread, message: &Message, running: bool) -> bool {
    running
        && message.role == Role::Assistant
        && message.tool_calls.is_empty()
        && thread.approvals.is_empty()
        && thread.prompts.is_empty()
        && thread.folder_requests.is_empty()
        && thread
            .messages
            .last()
            .is_some_and(|last| last.id == message.id)
}

/// Reasoning is still being written only while it is the newest part of the
/// running reply: once text or a tool call follows, that round has thought.
fn reasoning_live(thread: &Thread, message: &Message, running: bool) -> bool {
    running
        && message.text.is_empty()
        && message.tool_calls.is_empty()
        && thread
            .messages
            .last()
            .is_some_and(|last| last.id == message.id)
}

/// The reasoning a model streamed with a reply, collapsed above its text.
/// `live` while the reply is still streaming.
#[component]
fn MessageReasoning(message: Message, live: bool) -> Element {
    rsx! {
        Reasoning { state: if live { Lifecycle::Running } else { Lifecycle::Complete },
            Prose { class: "a206-message-reasoning", super::markdown::Markdown { source: message.reasoning.clone() } }
            if message.reasoning_shortened {
                Badge { tone: BadgeTone::Warning, "Reasoning was longer than a message keeps; the rest was not recorded" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{CodingBackend, Mode, PlanStep};

    #[test]
    fn a_running_conversation_says_whether_a_pause_holds_it() {
        let mut thread = Thread::new(Uuid::new_v4().to_string(), Mode::Chat);
        thread.state = RunState::Running;
        let working = run_status(&thread);
        assert_eq!(working.0, Lifecycle::Running);
        let mut statuses = vec![working.1];
        for (held, paused) in [(false, true), (true, true), (true, false)] {
            (thread.held, thread.paused) = (held, paused);
            let (lifecycle, label) = run_status(&thread);
            assert_eq!(lifecycle == Lifecycle::Queued, held, "{label}");
            statuses.push(label);
        }
        statuses.sort();
        statuses.dedup();
        assert_eq!(statuses.len(), 4, "{statuses:?}");
    }

    fn render(thread: Thread) -> String {
        #[derive(Props, Clone, PartialEq)]
        struct Shown {
            thread: Thread,
        }
        fn root(props: Shown) -> Element {
            rsx! { ThreadPlan { plan: props.thread.plan } }
        }
        let mut dom = VirtualDom::new_with_props(root, Shown { thread });
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    #[test]
    fn reasoning_shows_collapsed_with_its_state_and_any_shortening() {
        fn shown(message: Message, live: bool) -> String {
            #[derive(Props, Clone, PartialEq)]
            struct Shown {
                message: Message,
                live: bool,
            }
            fn root(props: Shown) -> Element {
                rsx! { MessageReasoning { message: props.message, live: props.live } }
            }
            let mut dom = VirtualDom::new_with_props(root, Shown { message, live });
            dom.rebuild_in_place();
            dioxus_ssr::render(&dom)
        }
        let mut message = Message::new(
            Role::Assistant,
            Uuid::new_v4().to_string(),
            0,
            CodingBackend::Native,
        );
        message.reasoning = Uuid::new_v4().to_string();
        let live = shown(message.clone(), true);
        assert!(live.contains(&message.reasoning), "{live}");
        assert!(live.contains("Thinking"), "{live}");
        assert!(!live.contains(" open"), "collapsed: {live}");
        assert!(!live.contains("not recorded"), "{live}");
        message.reasoning_shortened = true;
        let settled = shown(message.clone(), false);
        assert!(settled.contains("Thought"), "{settled}");
        assert!(settled.contains("the rest was not recorded"), "{settled}");
    }

    #[test]
    fn a_finished_reply_says_how_long_it_took_and_how_fast_it_wrote() {
        let mut message = Message::new(Role::Assistant, "Hi".into(), 0, CodingBackend::Native);
        message.timing = Some(a206_core::Timing {
            started: 10_000,
            first_output: Some(12_000),
            finished: Some(14_000),
            output_tokens: Some(100),
        });
        let html = message_html(message.clone(), false);
        assert!(
            html.contains("Responded in 4.0 s · 50.0 tokens/s"),
            "{html}"
        );
        // Still running: the status line times it, not the message.
        message.timing.as_mut().unwrap().finished = None;
        let html = message_html(message, true);
        assert!(!html.contains("Responded in"), "{html}");
    }

    #[test]
    fn a_message_from_another_day_names_its_date() {
        let zone = jiff::tz::TimeZone::UTC;
        let at = jiff::Timestamp::from_second(1_765_721_100)
            .unwrap()
            .to_zoned(zone);
        assert_eq!(sent_display(&at, at.date()), "14:05");
        let later = at.date().tomorrow().unwrap();
        assert_eq!(sent_display(&at, later), "Dec 14, 14:05");
        let next_year = jiff::civil::date(2026, 1, 2);
        assert_eq!(sent_display(&at, next_year), "Dec 14 2025, 14:05");
    }

    fn message_html(message: Message, streaming: bool) -> String {
        #[derive(Props, Clone, PartialEq)]
        struct Shown {
            message: Message,
            streaming: bool,
        }
        fn root(props: Shown) -> Element {
            rsx! { ChatMessage { message: props.message, linked: false, live: false, streaming: props.streaming } }
        }
        let mut dom = VirtualDom::new_with_props(root, Shown { message, streaming });
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    #[test]
    fn a_finished_reply_shows_its_time_author_and_a_copy_action() {
        let mut message = Message::new(
            Role::Assistant,
            format!("**{}**", Uuid::new_v4().simple()),
            1_700_000_000,
            CodingBackend::Native,
        );
        let html = message_html(message.clone(), false);
        assert!(html.contains("<time"), "{html}");
        assert!(html.contains("aria-label=\"Copy message\""), "{html}");
        assert!(html.contains(message.backend.label()), "{html}");
        assert!(html.contains("data-fc-state=\"complete\""), "{html}");
        assert!(html.contains("<strong>"), "rendered as Markdown: {html}");
        // While the reply is still being written it has no actions yet.
        let html = message_html(message.clone(), true);
        assert!(html.contains("data-fc-state=\"streaming\""), "{html}");
        assert!(!html.contains("Copy message"), "{html}");
        // A message recorded without a time shows none.
        message.at = 0;
        assert!(!message_html(message, false).contains("<time"));
    }

    #[test]
    fn what_a_person_typed_shows_as_typed() {
        let text = format!("**{}**", Uuid::new_v4().simple());
        let html = message_html(
            Message::new(Role::User, text.clone(), 1, CodingBackend::Native),
            false,
        );
        assert!(html.contains(&text), "{html}");
        assert!(!html.contains("<strong>"), "{html}");
    }

    #[test]
    fn only_the_newest_assistant_message_of_a_running_reply_is_streaming() {
        let mut thread = Thread::new(Uuid::new_v4().to_string(), Mode::default());
        let user = Message::new(Role::User, String::new(), 0, CodingBackend::Native);
        let reply = Message::new(Role::Assistant, String::new(), 0, CodingBackend::Native);
        thread.messages = vec![user.clone(), reply.clone()];
        assert!(streaming(&thread, &reply, true));
        assert!(!streaming(&thread, &reply, false));
        assert!(!streaming(&thread, &user, true));
        // A reply that asked for a tool is done, though the run goes on.
        let mut asked = reply.clone();
        asked.tool_calls = vec![
            serde_json::from_value(serde_json::json!({
                "id": "call", "tool": "tool", "arguments": "{}", "digest": "d", "state": "awaiting_approval",
            }))
            .unwrap(),
        ];
        thread.messages[1] = asked.clone();
        assert!(!streaming(&thread, &asked, true));
        thread.messages.push(user.clone());
        assert!(!streaming(&thread, &reply, true));
    }

    #[test]
    fn a_new_conversation_offers_the_commands_that_set_it_up() {
        for name in STARTING {
            assert!(
                crate::slash::COMMANDS.iter().any(|spec| spec.name == name),
                "{name} is a slash command"
            );
        }
        fn root() -> Element {
            rsx! { StartingCommands { thread: Uuid::nil() } }
        }
        let mut dom = VirtualDom::new(root);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        for name in STARTING {
            assert!(html.contains(&format!("/{name}")), "{html}");
        }
        assert!(
            html.contains("Commands to set this conversation up"),
            "{html}"
        );
        assert_eq!(fc_dioxus::testing::audit(&html).errors(), 0, "{html}");
    }

    #[test]
    fn setup_commands_step_aside_once_a_draft_is_typed() {
        fn root() -> Element {
            let drafts = use_context_provider(super::super::Drafts::new);
            let mut text = drafts.of(Uuid::nil()).text;
            use_hook(move || text.set("A brief".to_owned()));
            rsx! { StartingCommands { thread: Uuid::nil() } }
        }
        let mut dom = VirtualDom::new(root);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(!html.contains("/mode"), "{html}");
    }

    #[test]
    fn the_transcript_grows_with_each_token_message_call_and_question() {
        let mut thread = Thread::new(Uuid::new_v4().to_string(), Mode::default());
        let mut seen = vec![Growth::of(&thread, false)];
        let mut grew = |thread: &Thread, running: bool| {
            let growth = Growth::of(thread, running);
            assert!(!seen.contains(&growth), "unchanged after a change");
            seen.push(growth);
        };
        grew(&thread, true);
        thread.messages.push(Message::new(
            Role::User,
            "hi".into(),
            1,
            CodingBackend::Native,
        ));
        grew(&thread, true);
        thread.messages.push(Message::new(
            Role::Assistant,
            String::new(),
            2,
            CodingBackend::Native,
        ));
        grew(&thread, true);
        thread.messages[1].text.push_str(" token");
        grew(&thread, true);
        thread.messages[1].reasoning.push_str("thinking");
        grew(&thread, true);
        let mut call: a206_core::ToolCall = serde_json::from_value(serde_json::json!({
            "id": "call", "tool": "tool", "arguments": "{}", "digest": "d", "state": "running",
        }))
        .unwrap();
        thread.messages[1].tool_calls.push(call.clone());
        grew(&thread, true);
        call.output = Some("done".into());
        thread.messages[1].tool_calls[0] = call;
        grew(&thread, true);
        thread.plan.push(PlanStep {
            text: "step".into(),
            status: PlanStatus::Pending,
        });
        grew(&thread, true);
        grew(&thread, false);
    }

    #[test]
    fn only_a_send_seen_from_this_transcript_brings_the_reader_back() {
        let [one, other] = [Uuid::new_v4(), Uuid::new_v4()];
        // Opening a conversation, linked or not, is not a send.
        assert!(!sent_again(None, one, 3));
        assert!(sent_again(Some((one, 3)), one, 4));
        assert!(!sent_again(Some((one, 3)), one, 3));
        // Switching conversations counts the new one afresh.
        assert!(!sent_again(Some((one, 3)), other, 7));
    }

    #[test]
    fn reasoning_is_live_only_until_its_round_writes_text_or_calls_a_tool() {
        let mut thread = Thread::new(Uuid::new_v4().to_string(), Mode::default());
        let mut message = Message::new(Role::Assistant, String::new(), 0, CodingBackend::Native);
        message.reasoning = Uuid::new_v4().to_string();
        thread.messages.push(message.clone());
        assert!(reasoning_live(&thread, &message, true));
        assert!(!reasoning_live(&thread, &message, false));
        // The run carries on with text or tools: this round's thinking ended.
        let mut answered = message.clone();
        answered.text = Uuid::new_v4().to_string();
        thread.messages[0] = answered.clone();
        assert!(!reasoning_live(&thread, &answered, true));
        // An earlier round's reply is never live, even with no text.
        thread.messages.push(Message::new(
            Role::Assistant,
            Uuid::new_v4().to_string(),
            0,
            CodingBackend::Native,
        ));
        assert!(!reasoning_live(&thread, &message, true));
    }

    #[test]
    fn the_plan_shows_each_step_in_order_with_its_status() {
        let mut thread = Thread::new(Uuid::new_v4().to_string(), Mode::default());
        let mut statuses = PlanStatus::ALL.to_vec();
        statuses.push(PlanStatus::Done);
        thread.plan = statuses
            .into_iter()
            .map(|status| PlanStep {
                text: Uuid::new_v4().simple().to_string(),
                status,
            })
            .collect();
        let html = render(thread.clone());
        let at: Vec<_> = thread
            .plan
            .iter()
            .map(|step| html.find(&step.text).unwrap())
            .collect();
        assert!(at.windows(2).all(|pair| pair[0] < pair[1]), "{html}");
        for status in PlanStatus::ALL {
            assert!(html.contains(status.label()), "{html}");
        }
        assert!(html.contains("2 of 4 done"), "{html}");
    }
}
