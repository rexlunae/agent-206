//! What the clients say about triggers and scheduled messages: when they
//! are due, what fires them, and how each run went. [`form`] holds the
//! rules of the forms that add and edit them.
pub mod form;

use crate::extension::Value;
use crate::schedule::{Delivery, JobAuthor, JobKind, JobOutcome, Schedule, format_interval};
use crate::tickets::Party;
use crate::triggers::{
    FiringOutcome, TicketChangeKind, TicketFilter, Trigger, TriggerAuthor, TriggerSource,
};
use crate::words::{Tone, listed, party_name};
use crate::{Agents, Job, PluginSummary};
use jiff::{Timestamp, tz::TimeZone};
use std::collections::BTreeSet;

/// A Unix time in `zone`, as people read it.
pub fn show_time(at: u64, zone: &TimeZone) -> String {
    i64::try_from(at)
        .ok()
        .and_then(|at| Timestamp::from_second(at).ok())
        .map_or_else(
            || format!("{at} seconds after 1970"),
            |time| {
                time.to_zoned(zone.clone())
                    .strftime("%a %-d %b %Y, %H:%M %Z")
                    .to_string()
            },
        )
}

/// The days a schedule names, Sunday being 0: "Weekdays", "Mon and Thu".
fn days_words(days: &BTreeSet<u8>) -> String {
    const NAMES: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let weekend = [0, 6].into();
    let weekdays = (1..=5).collect();
    match days.len() {
        7 => "Every day".to_owned(),
        1 => days
            .iter()
            .filter_map(|day| form::WEEKDAYS.iter().find(|(known, _)| known == day))
            .map(|(_, name)| format!("{name}s"))
            .collect(),
        _ if *days == weekdays => "Weekdays".to_owned(),
        _ if *days == weekend => "Weekends".to_owned(),
        _ => {
            // A week starts on Monday here.
            let mut days: Vec<_> = days.iter().map(|day| (day + 6) % 7).collect();
            days.sort_unstable();
            let names = days.iter().map(|day| NAMES[usize::from((day + 1) % 7)]);
            listed(&names.collect::<Vec<_>>())
        }
    }
}

/// An interval inside a sentence: "hour", "15 minutes", "1h 30m 5s".
fn interval_words(seconds: u64) -> String {
    match form::IntervalUnit::of(seconds) {
        (n, form::IntervalUnit::Seconds) if n > 90 => format_interval(n),
        (n, unit) => unit.words(n),
    }
}

/// What a schedule means to someone in `zone`, in words.
pub fn describe(schedule: &Schedule, zone: &TimeZone) -> String {
    match schedule {
        Schedule::At { at } => format!("Once, {}", show_time(*at, zone)),
        Schedule::In { seconds } => format!("Once, in {}", format_interval(*seconds)),
        Schedule::Every {
            seconds,
            anchor: Some(anchor),
        } => format!(
            "Every {}, counted from {}",
            interval_words(*seconds),
            show_time(*anchor, zone)
        ),
        Schedule::Every {
            seconds,
            anchor: None,
        } => format!("Every {}", interval_words(*seconds)),
        Schedule::Cron {
            expression,
            zone: named,
        } => {
            let when = match form::calendar(expression) {
                Some((clock, days)) => {
                    format!("{} at {}", days_words(&days), clock.strftime("%H:%M"))
                }
                None => format!("Cron `{expression}`"),
            };
            match named {
                // Where the user is needs no saying.
                Some(named) if zone.iana_name() == Some(named.as_str()) => when,
                Some(named) => format!("{when} in {named}"),
                None => format!("{when} in the gateway’s time zone"),
            }
        }
    }
}

/// How a scheduled message's run went.
pub fn job_outcome(outcome: &JobOutcome, kind: &JobKind) -> (Tone, &'static str) {
    match outcome {
        JobOutcome::Running => (Tone::Info, "Running"),
        // A heartbeat that does not answer HEARTBEAT_OK found something.
        JobOutcome::Complete if *kind == JobKind::Heartbeat => (Tone::Warning, "Needs attention"),
        JobOutcome::Complete if matches!(kind, JobKind::Trigger { .. }) => {
            (Tone::Accent, "Fired; answered")
        }
        JobOutcome::Complete => (Tone::Success, "Complete"),
        JobOutcome::Quiet if matches!(kind, JobKind::Trigger { .. }) => {
            (Tone::Neutral, "Did not fire")
        }
        JobOutcome::Quiet => (Tone::Success, "Nothing needed attention"),
        JobOutcome::Failed => (Tone::Danger, "Failed"),
        JobOutcome::Cancelled => (Tone::Neutral, "Cancelled"),
        JobOutcome::Refused(_) => (Tone::Warning, "Not sent"),
        JobOutcome::Unrecorded => (Tone::Neutral, "Ended; result not recorded"),
    }
}

/// How a trigger's firing went.
pub fn firing_outcome(outcome: &FiringOutcome, source: &TriggerSource) -> (Tone, &'static str) {
    let heartbeat = matches!(source, TriggerSource::Heartbeat { .. });
    match outcome {
        FiringOutcome::Running => (Tone::Info, "Running"),
        FiringOutcome::Quiet if matches!(source, TriggerSource::ExtensionCheck { .. }) => {
            (Tone::Neutral, "Did not fire")
        }
        FiringOutcome::Quiet if heartbeat => (Tone::Success, "Nothing needed attention"),
        FiringOutcome::Quiet => (Tone::Neutral, "Nothing to do"),
        FiringOutcome::Opened { .. } => (Tone::Accent, "Opened a ticket"),
        FiringOutcome::Updated { .. } => (Tone::Accent, "Commented on its ticket"),
        // A heartbeat that does not answer HEARTBEAT_OK found something.
        FiringOutcome::Complete if heartbeat => (Tone::Warning, "Needs attention"),
        FiringOutcome::Complete => (Tone::Success, "Complete"),
        FiringOutcome::Failed(_) => (Tone::Danger, "Failed"),
        FiringOutcome::Cancelled => (Tone::Neutral, "Cancelled"),
        FiringOutcome::Refused(_) => (Tone::Warning, "Refused"),
        FiringOutcome::Unrecorded => (Tone::Neutral, "Ended; result not recorded"),
    }
}

/// How posting a run's reply to a messenger went.
pub fn delivery(delivery: &Delivery) -> (Tone, String) {
    match delivery {
        Delivery::Sent { parts: 1 } => (Tone::Success, "Reply posted".to_owned()),
        Delivery::Sent { parts } => (Tone::Success, format!("Reply posted in {parts} parts")),
        Delivery::Failed(_) => (Tone::Warning, "Reply not posted".to_owned()),
        Delivery::Posting => (Tone::Info, "Posting reply".to_owned()),
        Delivery::Unrecorded => (
            Tone::Neutral,
            "Stopped while posting reply; it may not have arrived".to_owned(),
        ),
    }
}

/// The extension `id` as the user knows it.
fn plugin_name<'a>(plugins: &'a [PluginSummary], id: &'a str) -> &'a str {
    plugins
        .iter()
        .find(|plugin| plugin.id == id)
        .map_or(id, |plugin| plugin.name.as_str())
}

/// What a scheduled extension check does.
pub fn check_summary(plugins: &[PluginSummary], extension: &str, check: &str) -> String {
    let plugin = plugins.iter().find(|plugin| plugin.id == extension);
    let name = plugin_name(plugins, extension);
    let found = plugin.and_then(|plugin| plugin.triggers.iter().find(|spec| spec.name == check));
    match (plugin, found) {
        (Some(_), Some(spec)) => format!(
            "Checks the trigger “{check}” of {name} each run: {} When it fires, the job sends what the extension reported, after the text below.",
            spec.description
        ),
        (Some(_), None) => format!(
            "Checks the trigger “{check}” of {name}, which no longer offers it; runs are refused until it does."
        ),
        (None, _) => format!(
            "Checks the trigger “{check}” of the extension {extension}, which is not installed; runs are refused until it is."
        ),
    }
}

/// An argument's value as text.
pub fn show_value(value: &Value) -> String {
    match value {
        Value::Nil => String::new(),
        Value::Bool(flag) => flag.to_string(),
        Value::Int(number) => number.to_string(),
        Value::Float(number) => number.to_string(),
        Value::Str(text) => text.clone(),
        Value::List(_) | Value::Map(_) => format!("{value:?}"),
    }
}

/// What a ticket change is called after "When a ticket is".
pub fn change_label(kind: &TicketChangeKind) -> String {
    match kind {
        TicketChangeKind::Opened => "opened".to_owned(),
        TicketChangeKind::Closed => "closed".to_owned(),
        TicketChangeKind::Commented => "commented on".to_owned(),
        TicketChangeKind::StatusChanged(status) => format!("moved to {}", status.label()),
    }
}

/// What makes a trigger fire, to someone in `zone`, in words.
pub fn describe_source(
    source: &TriggerSource,
    plugins: &[PluginSummary],
    zone: &TimeZone,
) -> String {
    match source {
        TriggerSource::Clock { schedule } => describe(schedule, zone),
        TriggerSource::Heartbeat { schedule } => {
            format!("{}, after reading HEARTBEAT.md", describe(schedule, zone))
        }
        TriggerSource::ExtensionCheck {
            schedule,
            extension,
            check,
            ..
        } => format!(
            "{}, when the check “{check}” of {} fires",
            describe(schedule, zone),
            plugin_name(plugins, extension)
        ),
        TriggerSource::TicketEvent { on, filter } => {
            let ways: Vec<String> = on.iter().map(change_label).collect();
            let filtered = if *filter == TicketFilter::default() {
                ""
            } else {
                ", for the tickets its filter matches"
            };
            format!("When a ticket is {}{filtered}", ways.join(" or "))
        }
    }
}

/// Which tickets `filter` keeps to, one part at a time.
pub fn filter_facts(filter: &TicketFilter, agents: Option<&Agents>) -> Vec<(&'static str, String)> {
    let named = |party: &Option<Party>| party.as_ref().map(|party| party_name(party, agents));
    [
        ("Kind", filter.kind.map(|kind| kind.label().to_owned())),
        (
            "Priority",
            filter.priority.map(|priority| priority.label().to_owned()),
        ),
        ("Assigned to", named(&filter.assignee)),
        ("Owned by", named(&filter.owner)),
        ("Part of ticket", filter.parent.map(|id| id.to_string())),
        ("Linked to", filter.link.clone()),
    ]
    .into_iter()
    .filter_map(|(what, value)| Some((what, value?)))
    .collect()
}

/// Whether `trigger` ran out of times: a one-time schedule that the
/// gateway fired at its time and then paused. Read from what the gateway
/// recorded, never this machine's clock, so Resume is hidden only once the
/// gateway would refuse it.
pub fn ran_out(trigger: &Trigger) -> bool {
    let Some(Schedule::At { at }) = trigger.source.schedule() else {
        return false;
    };
    !trigger.enabled
        && trigger
            .last
            .as_ref()
            .is_some_and(|last| last.due == Some(*at))
}

/// Who added a trigger.
pub fn trigger_author(author: &TriggerAuthor, agents: Option<&Agents>) -> String {
    match author {
        TriggerAuthor::User => "Added by you".to_owned(),
        TriggerAuthor::Agent(id) => {
            let name = party_name(&Party::Agent(id.clone()), agents);
            format!("Added by {name}, with your approval")
        }
    }
}

/// Who added a scheduled message.
pub fn job_author(author: &JobAuthor) -> &'static str {
    match author {
        JobAuthor::User => "Added by you",
        JobAuthor::Agent { .. } => "Added by the conversation's model, with your approval",
    }
}

const PAUSED: &str = "Paused; resuming skips the times it missed.";

/// When a trigger fires next, to someone in `zone`, or why it does not.
pub fn trigger_next(trigger: &Trigger, zone: &TimeZone) -> Result<String, &'static str> {
    match (trigger.enabled, trigger.next) {
        (true, Some(next)) => Ok(show_time(next, zone)),
        (false, _) if ran_out(trigger) => Err("It has fired at its time."),
        (false, _) => Err(PAUSED),
        (true, None) if trigger.source.schedule().is_some() => Err("It will not fire again."),
        (true, None) => Err("Waiting for a ticket change."),
    }
}

/// When a scheduled message is sent next, to someone in `zone`, or why it
/// is not.
pub fn job_next(job: &Job, zone: &TimeZone) -> Result<String, &'static str> {
    match (job.enabled, job.next) {
        (true, Some(next)) => Ok(show_time(next, zone)),
        (false, _) => Err(PAUSED),
        (true, None) => Err("It will not run again."),
    }
}

/// What a trigger or scheduled message waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Waits {
    /// Its next time.
    Time,
    /// A ticket to change.
    Change,
    /// Nothing: it is paused, or has no more times.
    Nothing,
}
impl Waits {
    pub fn trigger(trigger: &Trigger) -> Self {
        match (trigger.enabled, trigger.next, trigger.source.schedule()) {
            (true, Some(_), _) => Self::Time,
            (true, None, None) => Self::Change,
            _ => Self::Nothing,
        }
    }
    pub fn job(job: &Job) -> Self {
        match (job.enabled, job.next) {
            (true, Some(_)) => Self::Time,
            _ => Self::Nothing,
        }
    }
}

/// `triggers`, soonest first; those that wait for ticket changes next;
/// paused and finished ones last.
pub fn in_turn(triggers: &[Trigger]) -> Vec<&Trigger> {
    let mut triggers: Vec<&Trigger> = triggers.iter().collect();
    triggers.sort_by_key(|trigger| {
        let next = trigger.next.unwrap_or(u64::MAX);
        (Waits::trigger(trigger), next, trigger.name.clone())
    });
    triggers
}

#[cfg(test)]
mod tests;
