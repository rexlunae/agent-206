//! How long a run's steps take: live elapsed times while a reply runs,
//! "ran for" on finished steps and turns, and output speed in tokens per
//! second (RUN-080..084). Finished steps show the gateway's own measure;
//! only a step still running is timed against this client's clock.
use a206_core::{Message, Role, Thread, Timing, ToolCallState};
use fc_dioxus::prelude::*;

/// A duration given in milliseconds, as people read it: "412 ms", "4.2 s",
/// "1m 12s", "1h 3m".
pub(crate) fn duration(millis: u64) -> String {
    match millis {
        0..1_000 => format!("{millis} ms"),
        1_000..10_000 => format!("{:.1} s", millis as f64 / 1000.0),
        10_000..60_000 => format!("{} s", millis / 1000),
        60_000..3_600_000 => format!("{}m {}s", millis / 60_000, millis / 1000 % 60),
        _ => format!("{}h {}m", millis / 3_600_000, millis / 60_000 % 60),
    }
}

/// An output speed, e.g. "38.2 tokens/s".
pub(crate) fn rate(tokens_per_second: f64) -> String {
    if tokens_per_second >= 100.0 {
        format!("{tokens_per_second:.0} tokens/s")
    } else {
        format!("{tokens_per_second:.1} tokens/s")
    }
}

/// Milliseconds since the Unix epoch by this client's clock.
fn now() -> u64 {
    web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

/// This client's clock, advanced every second while the component lives.
fn use_clock() -> Signal<u64> {
    let mut clock = use_signal(now);
    use_future(move || async move {
        loop {
            futures_timer::Delay::new(std::time::Duration::from_secs(1)).await;
            clock.set(now());
        }
    });
    clock
}

/// The output speed of the latest reply that measured one.
pub(crate) fn latest_rate(thread: &Thread) -> Option<f64> {
    thread
        .messages
        .iter()
        .rev()
        .filter(|m| m.role == Role::Assistant)
        .find_map(|m| m.timing.as_ref().and_then(Timing::tokens_per_second))
}

/// What a finished reply's response took, and its output speed.
pub(crate) fn reply_note(timing: &Timing) -> Option<String> {
    let took = timing.duration()?;
    Some(match timing.tokens_per_second() {
        Some(speed) => format!("Responded in {} · {}", duration(took), rate(speed)),
        None => format!("Responded in {}", duration(took)),
    })
}

/// For each message, how long the run it ends ran, when it is the last
/// message of a finished run: the run its user message started, up to the
/// next message that started another. Steered messages start none, and a
/// summary compaction put between runs ends none.
pub(crate) fn turn_ends(messages: &[Message]) -> Vec<Option<u64>> {
    let mut ends = vec![None; messages.len()];
    // The open run's duration and its latest message.
    let mut open: Option<(Option<u64>, usize)> = None;
    for (index, message) in messages.iter().enumerate() {
        if message.role == Role::User && message.timing.is_some() {
            if let Some((Some(took), last)) = open {
                ends[last] = Some(took);
            }
            open = Some((message.timing.as_ref().and_then(Timing::duration), index));
        } else if message.compaction.is_none()
            && let Some((_, last)) = &mut open
        {
            *last = index;
        }
    }
    if let Some((Some(took), last)) = open {
        ends[last] = Some(took);
    }
    ends
}

/// What a running conversation is doing now and since when, by the
/// gateway's record.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Step {
    pub(crate) label: String,
    pub(crate) since: u64,
    /// While a reply streams: when its output began and how many
    /// characters have arrived, for an estimated speed.
    pub(crate) streamed: Option<(u64, usize)>,
}

/// The step a running conversation is on, when the gateway recorded one.
pub(crate) fn current_step(thread: &Thread) -> Option<Step> {
    let mut calls = thread
        .messages
        .iter()
        .rev()
        .flat_map(|m| m.tool_calls.iter());
    if let Some(call) = calls.find(|c| c.state == ToolCallState::Running)
        && let Some(timing) = call.timing
    {
        return Some(Step {
            label: format!("Running {}", call.tool),
            since: timing.started,
            streamed: None,
        });
    }
    if let Some(request) = thread.approvals.first() {
        return Some(Step {
            label: format!("Waiting for your approval of {}", request.tool),
            since: request.requested_at.saturating_mul(1000),
            streamed: None,
        });
    }
    let since = thread.model_started?;
    let writing = thread
        .messages
        .last()
        .filter(|m| m.role == Role::Assistant)
        .and_then(|m| m.timing.map(|t| (m, t)))
        .filter(|(_, t)| t.started == since && t.finished.is_none());
    Some(match writing {
        Some((message, timing)) if timing.first_output.is_some() => Step {
            label: if message.text.is_empty() {
                "Thinking".into()
            } else {
                "Writing".into()
            },
            since,
            // A coding backend's text spans its tool use, so its pace is
            // no measure of speed (RUN-084).
            streamed: timing
                .first_output
                .filter(|_| message.backend == a206_core::CodingBackend::Native)
                .map(|at| {
                    (
                        at,
                        message.text.chars().count() + message.reasoning.chars().count(),
                    )
                }),
        },
        _ => Step {
            label: "Waiting for the model".into(),
            since,
            streamed: None,
        },
    })
}

/// When the running conversation's run began: the message that started it.
pub(crate) fn run_started(thread: &Thread) -> Option<u64> {
    thread
        .messages
        .iter()
        .rev()
        .filter(|m| m.role == Role::User)
        .find_map(|m| m.timing.filter(|t| t.finished.is_none()))
        .map(|t| t.started)
}

/// Characters per token for an estimate while a reply streams: providers
/// report counts only when a response ends.
const CHARS_PER_TOKEN: f64 = 4.0;

/// The ticking part of the running conversation's status line: how long the
/// current step and the whole run have taken, and an estimated speed while
/// a reply streams. Only this re-renders each second.
#[component]
pub(crate) fn RunClock(step: Option<Step>, run: Option<u64>) -> Element {
    let clock = use_clock();
    let now = clock();
    let mut parts = vec![];
    if let Some(step) = &step {
        parts.push(duration(now.saturating_sub(step.since)));
        if let Some((from, chars)) = step.streamed {
            let millis = now.saturating_sub(from);
            if millis >= 1000 && chars > 0 {
                let speed = chars as f64 / CHARS_PER_TOKEN * 1000.0 / millis as f64;
                parts.push(format!("≈{}", rate(speed)));
            }
        }
    }
    if let Some(run) = run {
        parts.push(format!("{} in all", duration(now.saturating_sub(run))));
    }
    rsx! { Text { tag: HtmlTag::Span, tabular: true, title: "Elapsed by this device's clock; speeds while writing are estimated", {parts.join(" · ")} } }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::CodingBackend;

    #[test]
    fn durations_read_at_their_scale() {
        assert_eq!(duration(412), "412 ms");
        assert_eq!(duration(4_230), "4.2 s");
        assert_eq!(duration(42_000), "42 s");
        assert_eq!(duration(72_500), "1m 12s");
        assert_eq!(duration(3_780_000), "1h 3m");
    }

    fn message(role: Role, timing: Option<Timing>) -> Message {
        Message {
            timing,
            ..Message::new(role, String::new(), 1, CodingBackend::Native)
        }
    }
    fn ran(started: u64, finished: Option<u64>) -> Option<Timing> {
        Some(Timing {
            finished,
            ..Timing::starting(started)
        })
    }

    #[test]
    fn a_finished_run_ends_on_its_last_message_and_steers_start_none() {
        let messages = [
            message(Role::User, ran(1_000, Some(5_000))),
            message(Role::Assistant, None),
            // Steered into the run: no timing, so it continues it.
            message(Role::User, None),
            message(Role::Assistant, None),
            message(Role::User, ran(9_000, None)),
            message(Role::Assistant, None),
        ];
        assert_eq!(
            turn_ends(&messages),
            vec![None, None, None, Some(4_000), None, None]
        );
    }

    #[test]
    fn a_summary_between_runs_leaves_the_duration_on_the_reply() {
        let mut summary = message(Role::System, None);
        summary.compaction = Some(a206_core::Compaction {
            trigger: a206_core::CompactionTrigger::Manual,
            messages: 2,
            previous: None,
            input_tokens: None,
            context_limit: None,
            usage: a206_core::Usage {
                input_tokens: None,
                output_tokens: None,
                cost: None,
            },
            request: None,
        });
        let messages = [
            message(Role::User, ran(1_000, Some(3_000))),
            message(Role::Assistant, None),
            summary,
            message(Role::User, ran(5_000, Some(6_000))),
            message(Role::Assistant, None),
        ];
        assert_eq!(
            turn_ends(&messages),
            vec![None, Some(2_000), None, None, Some(1_000)]
        );
    }

    #[test]
    fn the_status_names_the_running_tool_then_the_model() {
        let mut thread = Thread::new("t".into(), a206_core::Mode::Chat);
        thread.messages.push(message(Role::User, ran(1_000, None)));
        thread.model_started = Some(2_000);
        let step = current_step(&thread).unwrap();
        assert_eq!(
            (step.label.as_str(), step.since),
            ("Waiting for the model", 2_000)
        );
        let mut reply = message(
            Role::Assistant,
            Some(Timing {
                first_output: Some(2_500),
                ..Timing::starting(2_000)
            }),
        );
        reply.text = "Hello".into();
        thread.messages.push(reply);
        let step = current_step(&thread).unwrap();
        assert_eq!(step.label, "Writing");
        assert_eq!(step.streamed, Some((2_500, 5)));
        assert_eq!(run_started(&thread), Some(1_000));
        // A coding backend's text is timed but not given a speed.
        thread.messages.last_mut().unwrap().backend = CodingBackend::Acp;
        let step = current_step(&thread).unwrap();
        assert_eq!((step.label.as_str(), step.streamed), ("Writing", None));
    }
}
