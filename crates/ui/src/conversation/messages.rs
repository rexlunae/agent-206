//! A conversation's transcript: its messages, what waits on the user, the
//! plan and the running response's status.
use super::size_label;
use a206_core::{
    Command, CompactionTrigger, ErrorKind, ErrorReport, ImageAttachment, Message, PlanStatus,
    Reply, Role, RunState, Thread,
};
use fc_dioxus::prelude::*;
use uuid::Uuid;

/// Everything above the composer. `running` includes a send this
/// conversation's composer is still waiting on.
#[component]
pub(super) fn Transcript(thread: Thread, target: Option<Uuid>, running: bool) -> Element {
    let id = thread.id;
    rsx! { div { class: "a206-messages",
        if thread.messages.is_empty() {
            Card { variant: CardVariant::Feature, class: "a206-chat-welcome",
                EmptyState { compact: true, title: rsx! { "New conversation" },
                    body: rsx! { if thread.model.is_some() { "Write a message to begin." } else { "Choose a model below. Use Manage models… in the selector to set up a provider." } },
                }
            }
        } else {
            Chat { label: name!("Messages"), ChatGroup {
                for message in &thread.messages {
                    ChatMessage { key: "{message.id}", message: message.clone(), linked: target == Some(message.id),
                        live: reasoning_live(&thread, message, running) }
                }
            } }
        }
        for request in &thread.approvals { crate::tools::PendingApproval { key: "{request.id}", thread: id, request: request.clone() } }
        for question in &thread.prompts { crate::prompts::PendingPrompt { key: "{question.id}", thread: id, question: question.clone() } }
        if !thread.plan.is_empty() { ThreadPlan { thread: thread.clone() } }
        if running { {let (state, label) = run_status(&thread); rsx! { AgentStatus { state, label: rsx! { "{label}" } } }} }
        if let Some(report) = thread.error.clone().filter(|_| !running && thread.state == RunState::Failed) {
            crate::error::ErrorNotice { report, title: "Run failed".to_string() }
        }
    } }
}

/// One message. `linked` scrolls to and marks it; `live` while its reasoning
/// is still streaming.
#[component]
fn ChatMessage(message: Message, linked: bool, live: bool) -> Element {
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
    rsx! { fc_dioxus::prelude::Message { role, state: Lifecycle::Complete, author: rsx! { "{author}" },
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
            MessageReasoning { message: message.clone(), live }
        }
        if !message.text.is_empty() || message.reasoning.is_empty() {
            p { class: "a206-message-text", "{message.text}" }
        }
        if !message.images.is_empty() {
            div { class: "a206-message-images",
                for image in &message.images { MessageImage { key: "{image.digest}", image: image.clone() } }
            }
        }
        for file in &message.attachments { Badge { Icon { name: IconName::File, size: IconSize::Sm } "{file.name} · {file.text.len()} B" } }
        for call in &message.tool_calls { crate::tools::ToolTrace { key: "{call.id}", call: call.clone() } }
    } }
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
fn ThreadPlan(thread: Thread) -> Element {
    let done = thread
        .plan
        .iter()
        .filter(|step| step.status == PlanStatus::Done)
        .count();
    let total = thread.plan.len();
    rsx! { Card { as_: CardTag::Section, class: "a206-plan", aria_label: "Plan",
        Cluster {
            strong { "Plan" }
            Text { tag: HtmlTag::Span, tone: TextTone::Muted, {format!("{done} of {total} done")} }
        }
        Progress { label: name!("Plan steps done"), value: ProgressValue::Of { value: done as f64, max: total as f64 } }
        ol { class: "a206-plan-steps",
            for (index, step) in thread.plan.iter().enumerate() {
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
            figcaption { "{image.name} · {size_label(image.size)}" }
        }
    }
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
            p { class: "a206-message-reasoning", "{message.reasoning}" }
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
            rsx! { ThreadPlan { thread: props.thread } }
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
