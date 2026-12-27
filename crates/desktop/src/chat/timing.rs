//! Timing, live run step tracking, output speed, and usage formatting for
//! chat transcripts and composer widgets (matching `crates/ui/src/conversation/timing.rs`).
use a206_core::{
    Catalog, CodingBackend, Message, ModelInfo, Role, Snapshot, Thread, Timing, ToolCallState,
};
use std::time::{SystemTime, UNIX_EPOCH};

/// A duration given in milliseconds, as people read it: "412 ms", "4.2 s",
/// "1m 12s", "1h 3m".
pub fn duration(millis: u64) -> String {
    match millis {
        0..1_000 => format!("{millis} ms"),
        1_000..10_000 => format!("{:.1} s", millis as f64 / 1000.0),
        10_000..60_000 => format!("{} s", millis / 1000),
        60_000..3_600_000 => format!("{}m {}s", millis / 60_000, millis / 1000 % 60),
        _ => format!("{}h {}m", millis / 3_600_000, millis / 60_000 % 60),
    }
}

/// An output speed, e.g. "38.2 tokens/s".
pub fn rate(tokens_per_second: f64) -> String {
    if tokens_per_second >= 100.0 {
        format!("{tokens_per_second:.0} tokens/s")
    } else {
        format!("{tokens_per_second:.1} tokens/s")
    }
}

/// Milliseconds since the Unix epoch by this device's clock.
pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

/// The output speed of the latest assistant reply that measured one.
pub fn latest_rate(thread: &Thread) -> Option<f64> {
    thread
        .messages
        .iter()
        .rev()
        .filter(|m| m.role == Role::Assistant)
        .find_map(|m| m.timing.as_ref().and_then(Timing::tokens_per_second))
}

/// What a finished reply's response took, and its output speed.
pub fn reply_note(timing: &Timing) -> Option<String> {
    let took = timing.duration()?;
    Some(match timing.tokens_per_second() {
        Some(speed) => format!("Responded in {} · {}", duration(took), rate(speed)),
        None => format!("Responded in {}", duration(took)),
    })
}

/// For each message, how long the run it ends ran (in milliseconds), when it
/// is the last message of a finished run: the run its user message started,
/// up to the next message that started another.
pub fn turn_ends(messages: &[Message]) -> Vec<Option<u64>> {
    let mut ends = vec![None; messages.len()];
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

/// What a running conversation is doing now and since when, by the gateway's
/// record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub label: String,
    pub since: u64,
    /// While a reply streams: when its output began and how many characters
    /// have arrived, for an estimated speed.
    pub streamed: Option<(u64, usize)>,
}

/// The step a running conversation is on, when the gateway recorded one.
pub fn current_step(thread: &Thread) -> Option<Step> {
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
            streamed: timing
                .first_output
                .filter(|_| message.backend == CodingBackend::Native)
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
pub fn run_started(thread: &Thread) -> Option<u64> {
    thread
        .messages
        .iter()
        .rev()
        .filter(|m| m.role == Role::User)
        .find_map(|m| m.timing.filter(|t| t.finished.is_none()))
        .map(|t| t.started)
}

/// Activity label while a conversation is running or paused.
pub fn run_status_label(thread: &Thread) -> String {
    match (thread.held, thread.paused) {
        (true, true) => "Paused before its next step".into(),
        (true, false) => "Waiting: a conversation that delegated this one is paused".into(),
        (false, true) => "Pausing after this step…".into(),
        (false, false) => thread
            .backend_activity
            .clone()
            .unwrap_or_else(|| format!("{} is working…", thread.backend.label())),
    }
}

/// Characters per token for an estimate while a reply streams.
const CHARS_PER_TOKEN: f64 = 4.0;

/// Format the live clock summary ("4.2 s · ≈38.2 tokens/s · 12 s in all") at `now`.
pub fn clock_summary(step: Option<&Step>, run: Option<u64>, now: u64) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(step) = step {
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
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// Catalog and model selected for `thread`, if any.
pub struct Selected<'a> {
    pub catalog: Option<&'a Catalog>,
    pub model: Option<&'a ModelInfo>,
}

impl<'a> Selected<'a> {
    pub fn of(snapshot: &'a Snapshot, thread: &Thread) -> Self {
        let Some(key) = thread.model.as_ref() else {
            return Self {
                catalog: None,
                model: None,
            };
        };
        let catalog = snapshot.catalog(key.provider);
        let model = catalog.and_then(|c| c.models.iter().find(|m| m.key == *key));
        Self { catalog, model }
    }
}

/// Percentage of the model's context window used by `input_tokens`.
pub fn context_percent(used: Option<u64>, limit: Option<u64>) -> Option<f32> {
    let used = used?;
    let limit = limit.filter(|&l| l > 0)?;
    Some((used as f64 / limit as f64 * 100.0).clamp(0.0, 100.0) as f32)
}

/// A token count shortened past 1,000, or a dash when unreported.
pub fn short_tokens(value: Option<u64>) -> String {
    match value {
        Some(v) if v >= 1_000_000 => format!("{:.1}M", v as f64 / 1_000_000.0),
        Some(v) if v >= 1_000 => format!("{:.1}k", v as f64 / 1_000.0),
        Some(v) => v.to_string(),
        None => "—".into(),
    }
}

/// A catalog's token balance, or else its balance in its currency, or "Balance —".
pub fn balance_label(catalog: Option<&Catalog>) -> String {
    balance(catalog).unwrap_or_else(|| "Balance —".into())
}

/// What is left on the account, where its provider says.
pub fn balance(catalog: Option<&Catalog>) -> Option<String> {
    catalog
        .and_then(|c| c.token_balance)
        .map(|v| format!("{} tokens", short_tokens(Some(v))))
        .or_else(|| {
            catalog.and_then(|c| {
                c.balance.map(|v| {
                    format!(
                        "{v:.2} {}",
                        c.balance_currency.as_deref().unwrap_or("units")
                    )
                })
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_and_rates_format_cleanly() {
        assert_eq!(duration(412), "412 ms");
        assert_eq!(duration(4_230), "4.2 s");
        assert_eq!(duration(42_000), "42 s");
        assert_eq!(duration(72_500), "1m 12s");
        assert_eq!(rate(38.24), "38.2 tokens/s");
        assert_eq!(rate(142.8), "143 tokens/s");
    }
}
