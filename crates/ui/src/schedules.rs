//! Schedules: triggers, which act for an agent on a project (TRG-092), and
//! the scheduled messages, heartbeat checks and extension checks that send to
//! one conversation, until they become triggers (TRG-100). The same gateway
//! commands as `agent206 trigger` and `agent206 schedule`; neither carries
//! authority of its own.
use crate::{PageFrame, State};
use a206_core::{
    Delivery, Job, JobKind, JobOutcome, PluginSummary, Schedule, Snapshot,
    extension::{Args, ParamKind, ParamSpec, TriggerSpec, Value},
    messengers::post_destinations,
    schedule::format_interval,
};
use fc_dioxus::prelude::*;
use jiff::{Timestamp, tz::TimeZone};
use uuid::Uuid;
mod controls;
mod form;
mod history;
mod job;
mod trigger_form;
mod triggers;
use form::AddJob;
use job::JobCard;

/// A Unix time in `zone`, as people read it.
fn show_time(at: u64, zone: &TimeZone) -> String {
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

/// What a schedule means, in words.
fn describe(schedule: &Schedule, zone: &TimeZone) -> String {
    match schedule {
        Schedule::At { at } => format!("Once, {}", show_time(*at, zone)),
        Schedule::In { seconds } => format!("Once, in {}", format_interval(*seconds)),
        Schedule::Every {
            seconds,
            anchor: Some(anchor),
        } => format!(
            "Every {}, counted from {}",
            format_interval(*seconds),
            show_time(*anchor, zone)
        ),
        Schedule::Every {
            seconds,
            anchor: None,
        } => format!("Every {}", format_interval(*seconds)),
        Schedule::Cron {
            expression,
            zone: Some(cron_zone),
        } => format!("Cron `{expression}` in {cron_zone}"),
        Schedule::Cron {
            expression,
            zone: None,
        } => format!("Cron `{expression}` in the gateway's time zone"),
    }
}

fn outcome(outcome: &JobOutcome, kind: &JobKind) -> (BadgeTone, &'static str) {
    match outcome {
        JobOutcome::Running => (BadgeTone::Info, "Running"),
        // A heartbeat that does not answer HEARTBEAT_OK found something.
        JobOutcome::Complete if *kind == JobKind::Heartbeat => {
            (BadgeTone::Warning, "Needs attention")
        }
        JobOutcome::Complete if matches!(kind, JobKind::Trigger { .. }) => {
            (BadgeTone::Accent, "Fired; answered")
        }
        JobOutcome::Complete => (BadgeTone::Success, "Complete"),
        JobOutcome::Quiet if matches!(kind, JobKind::Trigger { .. }) => {
            (BadgeTone::Neutral, "Did not fire")
        }
        JobOutcome::Quiet => (BadgeTone::Success, "Nothing needed attention"),
        JobOutcome::Failed => (BadgeTone::Danger, "Failed"),
        JobOutcome::Cancelled => (BadgeTone::Neutral, "Cancelled"),
        JobOutcome::Refused(_) => (BadgeTone::Warning, "Not sent"),
        JobOutcome::Unrecorded => (BadgeTone::Neutral, "Ended; result not recorded"),
    }
}

/// How posting a run's reply went, in words.
fn delivery(delivery: &Delivery) -> (BadgeTone, String) {
    match delivery {
        Delivery::Sent { parts: 1 } => (BadgeTone::Success, "Reply posted".to_owned()),
        Delivery::Sent { parts } => (BadgeTone::Success, format!("Reply posted in {parts} parts")),
        Delivery::Failed(_) => (BadgeTone::Warning, "Reply not posted".to_owned()),
        Delivery::Posting => (BadgeTone::Info, "Posting reply".to_owned()),
        Delivery::Unrecorded => (
            BadgeTone::Neutral,
            "Stopped while posting reply; it may not have arrived".to_owned(),
        ),
    }
}

/// The value the "Post replies to" field uses for no destination.
const NOWHERE: &str = "";

/// Choices for where a job's replies are posted: nowhere, each destination
/// configured now, and the job's current one if it no longer is.
fn delivery_choices(destinations: &[String], current: Option<&str>) -> Vec<SelectChoice> {
    let mut choices = vec![SelectChoice::new(NOWHERE, "Nowhere")];
    choices.extend(
        destinations
            .iter()
            .map(|to| SelectChoice::new(to.clone(), to.clone())),
    );
    if let Some(current) = current.filter(|c| !destinations.iter().any(|d| d == c)) {
        choices.push(SelectChoice::new(
            current,
            format!("{current} (no longer configured)"),
        ));
    }
    choices
}

/// What a trigger check does, naming the extension as the user knows it.
fn trigger_summary(plugins: &[PluginSummary], extension: &str, trigger: &str) -> String {
    let plugin = plugins.iter().find(|p| p.id == extension);
    let name = plugin.map_or(extension, |p| p.name.as_str());
    let found = plugin.and_then(|p| p.triggers.iter().find(|t| t.name == trigger));
    match (plugin, found) {
        (Some(_), Some(spec)) => format!(
            "Checks the trigger “{trigger}” of {name} each run: {} When it fires, the job sends what the extension reported, after the text below.",
            spec.description
        ),
        (Some(_), None) => format!(
            "Checks the trigger “{trigger}” of {name}, which no longer offers it; runs are refused until it does."
        ),
        (None, _) => format!(
            "Checks the trigger “{trigger}” of the extension {extension}, which is not installed; runs are refused until it is."
        ),
    }
}

/// An argument value as text.
fn show_value(value: &Value) -> String {
    match value {
        Value::Nil => String::new(),
        Value::Bool(flag) => flag.to_string(),
        Value::Int(number) => number.to_string(),
        Value::Float(number) => number.to_string(),
        Value::Str(text) => text.clone(),
        Value::List(_) | Value::Map(_) => format!("{value:?}"),
    }
}

/// Why a trigger argument typed into the form cannot be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
enum ArgInputError {
    #[error("{0} is required")]
    Missing(String),
    #[error("{name} must be {}", kind.label())]
    Kind { name: String, kind: ParamKind },
    #[error(
        "{0} takes a list or table; schedule this trigger with `agent206 schedule add --trigger`"
    )]
    Structured(String),
}

/// The arguments the form's fields give a trigger, by its declared kinds.
/// Empty fields are left out.
fn trigger_args(
    params: &[ParamSpec],
    inputs: &std::collections::BTreeMap<String, String>,
) -> Result<Args, ArgInputError> {
    let mut args = Args::new();
    for param in params {
        // Spaces may belong to a string; only parsed values drop them.
        let raw = inputs.get(&param.name).map_or("", String::as_str);
        let text = raw.trim();
        if text.is_empty() {
            if param.required {
                return Err(ArgInputError::Missing(param.name.clone()));
            }
            continue;
        }
        let wrong = || ArgInputError::Kind {
            name: param.name.clone(),
            kind: param.kind,
        };
        let value = match param.kind {
            ParamKind::String => Value::Str(raw.to_owned()),
            ParamKind::Integer => Value::Int(text.parse().map_err(|_| wrong())?),
            ParamKind::Number => Value::Float(text.parse().map_err(|_| wrong())?),
            ParamKind::Boolean => Value::Bool(text.parse().map_err(|_| wrong())?),
            ParamKind::Array | ParamKind::Object => {
                return Err(ArgInputError::Structured(param.name.clone()));
            }
        };
        args.insert(param.name.clone(), value);
    }
    Ok(args)
}

/// What the form's job sends.
#[derive(Debug, Clone, PartialEq)]
enum Sends {
    Message,
    Heartbeat,
    Trigger {
        extension: String,
        spec: TriggerSpec,
    },
}
impl Sends {
    /// The choice's value in the "Send" field.
    fn key(&self) -> String {
        match self {
            Self::Message => "message".into(),
            Self::Heartbeat => "heartbeat".into(),
            // Extension ids hold no `/`.
            Self::Trigger { extension, spec } => format!("trigger/{extension}/{}", spec.name),
        }
    }
}

/// What a job can send: a message, a heartbeat check, and each trigger of an
/// enabled extension, labelled with the extension's name.
fn send_choices(plugins: &[PluginSummary]) -> Vec<(Sends, String)> {
    let mut choices = vec![
        (Sends::Message, "A message".to_owned()),
        (
            Sends::Heartbeat,
            "A heartbeat check (HEARTBEAT.md)".to_owned(),
        ),
    ];
    for plugin in plugins.iter().filter(|p| p.enabled) {
        for spec in &plugin.triggers {
            choices.push((
                Sends::Trigger {
                    extension: plugin.id.clone(),
                    spec: spec.clone(),
                },
                format!("A trigger check: {} “{}”", plugin.name, spec.name),
            ));
        }
    }
    choices
}

fn title(snapshot: &Snapshot, thread: Uuid) -> Option<String> {
    snapshot.thread(thread).map(|t| t.title.clone())
}

#[component]
pub(crate) fn Schedules() -> Element {
    rsx! { PageFrame { icon: IconName::Clock, title: "Schedules", description: "Act for an agent on a clock, after a heartbeat or extension check, or when a ticket changes; or send one conversation a message on a schedule. Each runs with the permissions it has at the time.",
        // A panel left for another tab stays as it was, so a form in
        // progress is there on the way back.
        Tabs { label: name!("Schedules"), default_value: "triggers",
            tabs: rsx! {
                Tab { value: "triggers", "Triggers" }
                Tab { value: "messages", "Scheduled messages" }
            },
            TabPanel { value: "triggers", keep_mounted: true, triggers::TriggersSection {} }
            TabPanel { value: "messages", keep_mounted: true, ScheduledMessages {} }
        }
    } }
}

/// The jobs that send to one conversation, soonest first, with the form
/// that schedules another.
#[component]
fn ScheduledMessages() -> Element {
    let state = use_context::<State>();
    let snapshot = state.data.read();
    let mut jobs: Vec<&Job> = snapshot.jobs.iter().collect();
    // Soonest first; paused and finished jobs after every pending one.
    jobs.sort_by_key(|job| (job.next.is_none(), job.next, job.name.clone()));
    let destinations = post_destinations(&snapshot.settings.messengers);
    let mut adding = use_signal(|| false);
    rsx! {
        crate::forms::PageSection { title: "Scheduled messages", note: "A message, a heartbeat check of its HEARTBEAT.md, or what an extension's trigger reports, sent to one conversation once, on an interval or on a cron schedule, as if you typed it.".to_string(),
            actions: rsx! { Button { size: ButtonSize::Sm, variant: ButtonVariant::Secondary, aria_haspopup: "dialog", onclick: move |_| adding.set(true),
                Icon { name: IconName::Plus, size: IconSize::Sm } "Schedule a message" } },
            if jobs.is_empty() { EmptyState { compact: true, title: rsx! { "Nothing scheduled" }, body: rsx! { "Scheduled messages appear here, whether you add them or a conversation's model does with your approval." } } }
            for job in jobs {
                JobCard { key: "{job.id}", job: job.clone(), conversation: title(&snapshot, job.thread), destinations: destinations.clone(), plugins: snapshot.plugins.clone() }
            }
        }
        if adding() { AddJob { onclose: move |_| adding.set(false) } }
    }
}

#[cfg(test)]
mod tests;
