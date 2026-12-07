//! One scheduled job: what it sends where, when it runs next, how its
//! latest run went, and the controls that pause, run or remove it.
use super::{
    NOWHERE, delivery_choices, describe, history::JobHistory, outcome, show_time, show_value,
    trigger_summary,
};
use crate::{State, dispatch, error::ErrorNotice, route::Route};
use a206_core::{Command, Delivery, Job, JobAuthor, JobKind, JobOutcome, PluginSummary};
use fc_dioxus::prelude::*;
use jiff::tz::TimeZone;

#[component]
pub(super) fn JobCard(
    job: Job,
    conversation: Option<String>,
    destinations: Vec<String>,
    plugins: Vec<PluginSummary>,
) -> Element {
    let zone = TimeZone::system();
    let id = job.id;
    let history = use_signal(|| false);
    let author = match job.author {
        JobAuthor::User => "Added by you",
        JobAuthor::Agent { .. } => "Added by the conversation's model, with your approval",
    };
    rsx! { Card {
        CardHeader { CardTitle { "{job.name}" } CardSubtitle { "{describe(&job.schedule, &zone)}" } }
        CardBody {
            Cluster {
                if job.enabled { Badge { tone: BadgeTone::Accent, "Active" } } else { Badge { "Paused" } }
                if job.kind == JobKind::Heartbeat { Badge { "Heartbeat check" } }
                if matches!(job.kind, JobKind::Trigger { .. }) { Badge { "Trigger check" } }
                Text { tag: HtmlTag::Span, tone: TextTone::Muted, "{author}" }
            }
            p { "To " match conversation {
                Some(title) => rsx! { LinkButton { size: ButtonSize::Sm, variant: ButtonVariant::Ghost, href: Route::Chat { id: job.thread, split: None, message: None }.to_string(), "{title}" } },
                None => rsx! { Text { tag: HtmlTag::Span, tone: TextTone::Muted, "a conversation that no longer exists" } },
            } }
            JobPayload { job: job.clone(), plugins }
            JobTiming { job: job.clone() }
            DeliveryField { id, heartbeat: job.kind == JobKind::Heartbeat, deliver_to: job.deliver_to.clone(), destinations }
            if history() { JobHistory { job: job.clone() } }
        }
        CardFooter { JobActions { id, enabled: job.enabled, history } }
    } }
}

/// What each run sends: the message, the heartbeat checklist, or a trigger
/// check with its arguments.
#[component]
fn JobPayload(job: Job, plugins: Vec<PluginSummary>) -> Element {
    match &job.kind {
        JobKind::Message => rsx! { blockquote { class: "a206-quote", "{job.text}" } },
        JobKind::Heartbeat => {
            rsx! { Text { tone: TextTone::Muted, "Sends the checklist in HEARTBEAT.md at the conversation's project root, read when it runs. A reply of exactly HEARTBEAT_OK means nothing needed attention." } }
        }
        JobKind::Trigger {
            extension,
            trigger,
            args,
        } => rsx! {
            Text { tone: TextTone::Muted, "{trigger_summary(&plugins, extension, trigger)}" }
            if !args.is_empty() {
                DescriptionList { for (name, value) in args.iter() { DescriptionItem { key: "{name}", term: rsx! { "{name}" }, "{show_value(value)}" } } }
            }
            if !job.text.is_empty() { blockquote { class: "a206-quote", "{job.text}" } }
        },
    }
}

/// When the job runs next, and how its latest run went.
#[component]
fn JobTiming(job: Job) -> Element {
    let zone = TimeZone::system();
    rsx! {
        Text { tone: TextTone::Muted, match (job.enabled, job.next) {
            (true, Some(next)) => format!("Next: {}", show_time(next, &zone)),
            (false, _) => "Paused; resuming skips the times it missed.".to_owned(),
            (true, None) => "It will not run again.".to_owned(),
        } }
        if let Some(last) = &job.last {
            { let (tone, label) = outcome(&last.outcome, &job.kind); rsx! {
                Cluster { Text { tag: HtmlTag::Span, tone: TextTone::Muted, "Latest run {show_time(last.at, &zone)}" } Badge { tone, "{label}" } }
            } }
            RunFailures { outcome: last.outcome.clone(), delivery: last.delivery.clone(), refused: "The latest run was not sent", failed: "The latest reply was not posted" }
        }
    }
}

/// Why a run was not sent, or its reply not posted, under the given titles.
#[component]
pub(super) fn RunFailures(
    outcome: JobOutcome,
    delivery: Option<Delivery>,
    refused: &'static str,
    failed: &'static str,
) -> Element {
    rsx! {
        if let JobOutcome::Refused(report) = outcome { ErrorNotice { report, title: refused.to_string() } }
        if let Some(Delivery::Failed(report)) = delivery { ErrorNotice { report, title: failed.to_string() } }
    }
}

/// Where each completed run's reply is posted.
#[component]
fn DeliveryField(
    id: uuid::Uuid,
    heartbeat: bool,
    deliver_to: Option<String>,
    destinations: Vec<String>,
) -> Element {
    let state = use_context::<State>();
    let choices = delivery_choices(&destinations, deliver_to.as_deref());
    let selected = use_memo(use_reactive!(|deliver_to| Some(
        deliver_to.unwrap_or_else(|| NOWHERE.to_owned())
    )));
    let replies = if heartbeat {
        "Post replies that need attention to"
    } else {
        "Post replies to"
    };
    rsx! {
        Field { label: rsx! { "{replies}" }, hint: rsx! { "A webhook, or an allowed chat of a connected messenger, from Messengers. Each completed run's reply is also posted there." },
            Select { label: name!("Messenger the replies are posted to"), value: ReadSignal::from(selected), options: choices,
                onchange: move |to: String| dispatch(state, Command::SetJobDelivery { id, to: Some(to).filter(|to| to != NOWHERE) })
            }
        }
    }
}

/// Pause or resume, run now, show the history, remove.
#[component]
fn JobActions(id: uuid::Uuid, enabled: bool, history: Signal<bool>) -> Element {
    let state = use_context::<State>();
    let mut history = history;
    rsx! {
        Button { variant: ButtonVariant::Secondary, onclick: move |_| dispatch(state, Command::SetJobEnabled { id, enabled: !enabled }), if enabled { "Pause" } else { "Resume" } }
        Button { variant: ButtonVariant::Secondary, onclick: move |_| dispatch(state, Command::RunJob { id }), "Run now" }
        Button { variant: ButtonVariant::Ghost, onclick: move |_| history.toggle(), if history() { "Hide run history" } else { "Run history" } }
        Button { variant: ButtonVariant::Ghost, onclick: move |_| dispatch(state, Command::RemoveJob { id }), "Remove" }
    }
}
