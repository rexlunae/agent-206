//! The card a helper shows in the conversation that started it (GW-027):
//! its title, state and latest report, its recent messages when expanded,
//! and controls to steer, pause, resume or stop it.
use crate::{State, client::dispatch, error::ErrorNotice, route::Route};
use a206_core::{Command, ErrorReport, HelperReport, Role, RunState, Thread};
use fc_dioxus::prelude::*;
use uuid::Uuid;

/// Messages the expanded card shows, newest last.
const RECENT: usize = 4;
/// Longest message text the card shows; the rest is in its conversation.
const CLIP: usize = 600;

/// What the card shows of one helper, read when the snapshot changes.
#[derive(Debug, Clone, PartialEq)]
struct Shown {
    title: String,
    state: RunState,
    paused: bool,
    /// Its run waits because it or an ancestor is paused.
    held: bool,
    report: Option<HelperReport>,
    /// Tool calls waiting for the user.
    approvals: usize,
    recent: Vec<(Role, String)>,
    pausable: bool,
    resumable: bool,
}
impl Shown {
    fn of(thread: &Thread) -> Self {
        let mut recent: Vec<(Role, String)> = thread
            .messages
            .iter()
            .rev()
            .filter(|m| matches!(m.role, Role::User | Role::Assistant) && !m.text.trim().is_empty())
            .take(RECENT)
            .map(|m| (m.role.clone(), clip(m.text.trim())))
            .collect();
        recent.reverse();
        Self {
            title: thread.title.clone(),
            state: thread.state.clone(),
            paused: thread.paused,
            held: thread.held,
            report: thread.report.as_deref().cloned(),
            approvals: thread.approvals.len(),
            recent,
            pausable: crate::running::pausable(thread),
            resumable: crate::running::resumable(thread),
        }
    }
    /// The badge for its state; a pause outranks running.
    fn badge(&self) -> (BadgeTone, &'static str) {
        match self.state {
            RunState::Running if self.paused || self.held => (BadgeTone::Warning, "Paused"),
            RunState::Running if self.approvals > 0 => (BadgeTone::Warning, "Waiting on you"),
            ref other => super::state(other),
        }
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

/// The report line: its status, with progress when it gave one.
fn report_line(report: &HelperReport) -> String {
    match report.progress {
        Some(progress) => format!("{} ({progress}%)", report.status),
        None => report.status.clone(),
    }
}

/// The shell's notice for a refused message whose card is gone.
const UNSENT: &str = "A message for a helper was not taken; open the helper to send it again.";

/// One helper's card, where its parent started it.
#[component]
pub(crate) fn HelperCard(thread: Uuid) -> Element {
    let state = use_context::<State>();
    let shown = use_memo(use_reactive!(|thread| {
        state.data.read().thread(thread).map(Shown::of)
    }));
    let mut text = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let mut failure = use_signal(|| None::<ErrorReport>);
    let Some(helper) = shown() else {
        return rsx! { Text { tone: TextTone::Muted, "This helper no longer exists." } };
    };
    let (tone, label) = helper.badge();
    let running = helper.state == RunState::Running;
    let send = move |_| {
        let typed = text.peek().trim().to_owned();
        if typed.is_empty() || *busy.peek() {
            return;
        }
        let kept = text.peek().clone();
        // A running helper reads it before its next round; one whose run
        // ended continues with it.
        let command = if running {
            Command::Steer {
                thread,
                text: typed,
            }
        } else {
            Command::Send {
                thread,
                text: typed,
                attachments: vec![],
                images: vec![],
            }
        };
        text.set(String::new());
        busy.set(true);
        failure.set(None);
        // Refused, the text comes back to be tried again, unless something
        // newer was typed meanwhile.
        crate::send_from(state, command, busy, failure, Some(UNSENT), move |taken| {
            if !taken && text.peek().is_empty() {
                text.set(kept);
            }
            dioxus::core::spawn_forever(crate::refresh(state));
        });
    };
    rsx! { Card { variant: CardVariant::Elevated,
        CardHeader { CardTitle { "{helper.title}" } }
        CardBody { Stack {
            Cluster { Badge { tone: BadgeTone::Accent, "Helper" } Badge { tone, "{label}" } }
            match &helper.report {
                Some(report) => rsx! {
                    Text { strong { "Latest report: " } {report_line(report)} }
                    if let Some(detail) = &report.detail { Text { tone: TextTone::Muted, "{detail}" } }
                },
                None => rsx! { Text { tone: TextTone::Muted, "No report yet." } },
            }
            // Collapsed, the card is its title, state and report; expanded,
            // what was said and a way to say more.
            Disclosure { summary: rsx! { if running { "Messages and steering" } else { "Messages" } },
                Stack {
                    if helper.recent.is_empty() { Text { tone: TextTone::Muted, "No messages yet." } }
                    for (index, (role, said)) in helper.recent.iter().cloned().enumerate() {
                        Text { key: "{index}",
                            strong { if role == Role::User { "Task or steering: " } else { "Helper: " } }
                            "{said}"
                        }
                    }
                    Field { label: rsx! { if running { "Steer this helper" } else { "Send this helper more" } },
                        hint: rsx! { if running { "It reads this before its next step." } else { "It continues with this." } },
                        Textarea { autosize: true, rows: "1", value: ReadSignal::from(text), oninput: move |value| text.set(value) }
                    }
                    Cluster { Button { size: ButtonSize::Sm, variant: ButtonVariant::Primary, disabled: busy(), onclick: send, if running { "Steer" } else { "Send" } } }
                    if let Some(report) = failure() {
                        ErrorNotice { report, title: "Message not sent".to_string() }
                    }
                }
            }
        } }
        CardFooter { Cluster {
            if helper.resumable {
                Button { size: ButtonSize::Sm, variant: ButtonVariant::Secondary, onclick: move |_| dispatch(state, Command::ResumeRun { thread }), "Resume" }
            }
            if helper.pausable {
                Button { size: ButtonSize::Sm, variant: ButtonVariant::Secondary, onclick: move |_| dispatch(state, Command::PauseRun { thread }), "Pause" }
            }
            if running {
                Button { size: ButtonSize::Sm, variant: ButtonVariant::Ghost, onclick: move |_| dispatch(state, Command::CancelRun { thread }), "Stop" }
            }
            LinkButton { size: ButtonSize::Sm, variant: ButtonVariant::Ghost, href: Route::chat(thread).to_string(), "Open conversation" }
        } }
    } }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pause_or_a_waiting_approval_outranks_running() {
        let mut thread = Thread::new("Find the flaky test".into(), a206_core::Mode::Code);
        thread.state = RunState::Running;
        assert_eq!(Shown::of(&thread).badge().1, "Running");
        thread.held = true;
        assert_eq!(Shown::of(&thread).badge().1, "Paused");
        thread.held = false;
        thread.approvals.push(a206_core::ApprovalRequest {
            id: Uuid::new_v4(),
            message: Uuid::new_v4(),
            call: "c".into(),
            tool: "t".into(),
            arguments: "{}".into(),
            digest: String::new(),
            capabilities: Default::default(),
            requested_at: 0,
        });
        assert_eq!(Shown::of(&thread).badge().1, "Waiting on you");
    }

    #[test]
    fn the_card_shows_the_latest_messages_clipped_and_the_report_with_progress() {
        let mut thread = Thread::new("t".into(), a206_core::Mode::Code);
        for (index, text) in ["one", "", "two", "three", "four", &"é".repeat(CLIP)]
            .into_iter()
            .enumerate()
        {
            let role = if index % 2 == 0 {
                Role::User
            } else {
                Role::Assistant
            };
            let message = a206_core::Message::new(role, text.to_owned(), 0, Default::default());
            thread.messages.push(message);
        }
        let shown = Shown::of(&thread);
        let texts: Vec<&str> = shown.recent.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(&texts[..3], ["two", "three", "four"]);
        assert!(texts[3].ends_with('…') && texts[3].len() <= CLIP + '…'.len_utf8());
        let report = HelperReport {
            status: "Reading tests".into(),
            detail: None,
            progress: Some(40),
            at: 0,
            number: 1,
        };
        assert_eq!(report_line(&report), "Reading tests (40%)");
    }
}
