//! The form that schedules a job: what it sends, to which conversation,
//! and when.
use super::{
    Sends,
    controls::{
        IntervalFields, IntervalUnit, WEEKDAYS, WeekdayChoice, ZoneSelector, calendar_expression,
    },
    send_choices, trigger_args,
};
use crate::State;
use a206_core::{
    Command, JobKind, Schedule, ScheduleInputError,
    extension::{ParamKind, ParamSpec},
    schedule::{parse_interval, parse_local},
};
use fc_dioxus::prelude::*;
use jiff::tz::TimeZone;
use uuid::Uuid;

/// How the form's job repeats.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
    Once,
    Every,
    Daily,
    Weekly,
    Cron,
}
impl Kind {
    pub(super) const ALL: [Self; 5] = [
        Self::Once,
        Self::Every,
        Self::Daily,
        Self::Weekly,
        Self::Cron,
    ];
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Once => "Once",
            Self::Every => "On an interval",
            Self::Daily => "Daily",
            Self::Weekly => "Weekly",
            Self::Cron => "Custom cron (advanced)",
        }
    }
}

/// The schedule the form describes, or why it cannot be one.
pub(super) fn form_schedule(
    kind: Kind,
    date: &str,
    time: &str,
    zone: &str,
    every: &str,
    cron: &str,
) -> Option<Result<Schedule, ScheduleInputError>> {
    match kind {
        Kind::Once if date.trim().is_empty() || time.trim().is_empty() => None,
        Kind::Once => Some(parse_local(date, time, zone).map(|at| Schedule::At { at })),
        Kind::Every if every.trim().is_empty() => None,
        // The gateway counts the interval from when it accepts the job, by
        // its own clock.
        Kind::Every => Some(parse_interval(every).map(|seconds| Schedule::Every {
            seconds,
            anchor: None,
        })),
        Kind::Cron | Kind::Daily | Kind::Weekly if cron.trim().is_empty() => None,
        Kind::Cron | Kind::Daily | Kind::Weekly => Some(Ok(Schedule::Cron {
            expression: cron.trim().to_owned(),
            zone: Some(zone.trim().to_owned()).filter(|z| !z.is_empty()),
        })),
    }
}

/// The form's schedule fields. Every kind keeps its own values, so switching
/// the kind back and forth loses nothing typed.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct When {
    kind: Signal<Kind>,
    date: Signal<String>,
    time: Signal<String>,
    every: Signal<String>,
    interval_unit: Signal<IntervalUnit>,
    calendar_time: Signal<String>,
    weekdays: Signal<Vec<u8>>,
    cron: Signal<String>,
    zone: Signal<String>,
}

impl When {
    pub(super) fn use_when() -> Self {
        Self {
            kind: use_signal(|| Kind::Daily),
            date: use_signal(String::new),
            time: use_signal(String::new),
            every: use_signal(|| "1".to_owned()),
            interval_unit: use_signal(|| IntervalUnit::Days),
            calendar_time: use_signal(|| "09:00".to_owned()),
            weekdays: use_signal(|| vec![1, 2, 3, 4, 5]),
            cron: use_signal(String::new),
            // The client's own zone; the field shows it so it is never assumed.
            zone: use_signal(|| {
                TimeZone::system()
                    .iana_name()
                    .unwrap_or_default()
                    .to_owned()
            }),
        }
    }

    /// The schedule the fields describe, or why they cannot be one.
    pub(super) fn schedule(self) -> Option<Result<Schedule, ScheduleInputError>> {
        let kind = (self.kind)();
        let expression = match kind {
            Kind::Daily => calendar_expression(&(self.calendar_time)(), None).unwrap_or_default(),
            Kind::Weekly => calendar_expression(&(self.calendar_time)(), Some(&(self.weekdays)()))
                .unwrap_or_default(),
            _ => (self.cron)(),
        };
        let interval = (self.interval_unit)()
            .duration(&(self.every)())
            .unwrap_or_default();
        form_schedule(
            kind,
            &(self.date)(),
            &(self.time)(),
            &(self.zone)(),
            &interval,
            &expression,
        )
    }
}

/// The form that schedules a message, in a dialog. It closes once the
/// gateway accepted the schedule; a refusal stays inside it.
#[component]
pub(super) fn AddJob(onclose: EventHandler<()>) -> Element {
    let state = use_context::<State>();
    let mut name = use_signal(String::new);
    let default_thread = {
        let data = state.data.peek();
        (data.threads.len() == 1).then(|| data.threads[0].id.to_string())
    };
    let mut thread = use_signal(|| default_thread);
    let text = use_signal(String::new);
    let sends = use_signal(|| Sends::Message);
    let inputs = use_signal(std::collections::BTreeMap::<String, String>::new);
    let when = When::use_when();
    let conversations = state
        .data
        .read()
        .threads
        .iter()
        .map(|t| SelectChoice::new(t.id.to_string(), t.title.clone()))
        .collect::<Vec<_>>();
    let schedule = when.schedule();
    let invalid = match &schedule {
        Some(Err(error)) => Some(error.to_string()),
        _ => None,
    };
    let target = thread().and_then(|id| id.parse::<Uuid>().ok());
    let prepared_schedule = schedule.and_then(Result::ok);
    let job_kind = match sends() {
        Sends::Message => Ok(JobKind::Message),
        Sends::Heartbeat => Ok(JobKind::Heartbeat),
        Sends::Trigger { extension, spec } => {
            trigger_args(&spec.params, &inputs()).map(|args| JobKind::Trigger {
                extension,
                trigger: spec.name,
                args,
            })
        }
    };
    let ready = !name().trim().is_empty()
        && (sends() != Sends::Message || !text().trim().is_empty())
        && target.is_some()
        && prepared_schedule.is_some()
        && job_kind.is_ok();
    let arg_error = job_kind.as_ref().err().map(ToString::to_string);
    rsx! { crate::forms::FormDialog { title: "Schedule a message", submit: "Schedule", size: DialogSize::Lg, onclose, ready,
        description: "The gateway checks the schedule and the conversation when you add it.",
        onsubmit: move |saving| {
            let Some(schedule) = prepared_schedule.clone() else { return };
            let Some(thread) = target else { return };
            let Ok(kind) = job_kind.clone() else { return };
            let text = if kind == JobKind::Heartbeat { String::new() } else { text() };
            crate::submit(state, Command::ScheduleJob { name: name().trim().to_owned(), thread, text, schedule, kind }, saving);
        },
        GridAuto {
            Field { label: rsx! { "Name" }, Input { value: ReadSignal::from(name), oninput: move |v| name.set(v), placeholder: "Morning summary" } }
            Field { label: rsx! { "Conversation" }, Select { label: name!("Conversation to message"), value: ReadSignal::from(thread), placeholder: "Choose a conversation", options: conversations, onchange: move |id: String| thread.set(Some(id)) } }
            SendFields { sends, text, inputs, arg_error }
            RepeatFields { when, invalid }
        }
    } }
}

/// What the job sends: a message, a heartbeat check, or an extension
/// trigger's report with its arguments.
#[component]
fn SendFields(
    sends: Signal<Sends>,
    text: Signal<String>,
    inputs: Signal<std::collections::BTreeMap<String, String>>,
    arg_error: Option<String>,
) -> Element {
    let state = use_context::<State>();
    let (mut sends, mut text, mut inputs) = (sends, text, inputs);
    let choices = send_choices(&state.data.read().plugins);
    let options = choices
        .iter()
        .map(|(choice, label)| SelectChoice::new(choice.key(), label.clone()))
        .collect::<Vec<_>>();
    let selected = use_memo(move || Some(sends().key()));
    rsx! {
        Field { label: rsx! { "Send" }, hint: rsx! { "Triggers come from enabled extensions." }, Select { label: name!("What the job sends"), value: ReadSignal::from(selected), options,
            onchange: move |key: String| if let Some((choice, _)) = choices.iter().find(|(c, _)| c.key() == key) {
                sends.set(choice.clone());
                inputs.set(Default::default());
            }
        } }
        match sends() {
            Sends::Heartbeat => rsx! {
                Text { tone: TextTone::Muted, "The conversation's project needs a HEARTBEAT.md checklist, and the conversation needs permission to read the project." }
            },
            Sends::Message => rsx! {
                Field { label: rsx! { "Message" }, Textarea { value: ReadSignal::from(text), oninput: move |v| text.set(v), rows: "3" } }
            },
            Sends::Trigger { spec, .. } => rsx! {
                Text { tone: TextTone::Muted, "{spec.description} Each run checks it with the conversation's permissions at the time; the extension also needs the permissions the trigger uses. A run that finds nothing sends nothing." }
                for param in spec.params.clone() {
                    ArgField { key: "{param.name}", param: param.clone(), value: inputs().get(&param.name).cloned().unwrap_or_default(),
                        oninput: move |v: String| { inputs.write().insert(param.name.clone(), v); }
                    }
                }
                if let Some(error) = arg_error { Text { tone: TextTone::Muted, role: "status", "{error}" } }
                Field { label: rsx! { "When it fires" }, hint: rsx! { "Optional. Sent before the extension's report, such as what to do about it." }, Textarea { value: ReadSignal::from(text), oninput: move |v| text.set(v), rows: "2" } }
            },
        }
    }
}

/// How the job repeats, with the fields its kind needs; `invalid` is why
/// they do not make a schedule yet.
#[component]
pub(super) fn RepeatFields(when: When, invalid: Option<String>) -> Element {
    let When {
        mut kind,
        mut date,
        mut time,
        every,
        interval_unit,
        mut calendar_time,
        weekdays,
        mut cron,
        zone,
    } = when;
    let kind_label = use_memo(move || Some(kind().label().to_owned()));
    rsx! {
        Field { label: rsx! { "Repeat" }, Select { label: name!("How it repeats"), value: ReadSignal::from(kind_label),
            options: Kind::ALL.into_iter().map(|k| SelectChoice::new(k.label(), k.label())).collect(),
            onchange: move |label: String| if let Some(k) = Kind::ALL.into_iter().find(|k| k.label() == label) { kind.set(k) }
        } }
        match kind() {
            Kind::Once => rsx! {
                Field { label: rsx! { "Date" }, Input { r#type: InputType::Date, value: ReadSignal::from(date), oninput: move |v| date.set(v) } }
                Field { label: rsx! { "Time" }, Input { r#type: InputType::Time, value: ReadSignal::from(time), oninput: move |v| time.set(v) } }
            },
            Kind::Every => rsx! {
                IntervalFields { amount: every, unit: interval_unit }
                if let Some(error) = invalid.clone() { p { role: "status", "{error}" } }
            },
            Kind::Daily | Kind::Weekly => rsx! {
                Field { label: rsx! { "Time" }, hint: rsx! { "Wall-clock time in the selected time zone." }, Input { aria_label: "Repeat time", r#type: InputType::Time, step: "60", value: ReadSignal::from(calendar_time), oninput: move |v| calendar_time.set(v) } }
                if kind() == Kind::Weekly {
                    fieldset { legend { "Days of the week" }
                        Cluster { for (day, label) in WEEKDAYS { WeekdayChoice { key: "{day}", day, label, days: weekdays } } }
                    }
                    if weekdays.read().is_empty() { p { role: "status", "Choose at least one day." } }
                }
            },
            Kind::Cron => rsx! {
                Field { label: rsx! { "Cron expression" }, hint: rsx! { "Five fields, or six with seconds first." }, Input { value: ReadSignal::from(cron), oninput: move |v| cron.set(v), placeholder: "0 9 * * 1-5" } }
            },
        }
        if kind() != Kind::Every {
            ZoneSelector { zone, gateway_default: kind() != Kind::Once }
            if kind() == Kind::Once && let Some(error) = invalid { p { role: "status", "{error}" } }
        }
    }
}

/// A field for one trigger parameter, labelled with its declaration.
#[component]
pub(super) fn ArgField(param: ParamSpec, value: String, oninput: EventHandler<String>) -> Element {
    let value = use_memo(use_reactive!(|value| value));
    let selected = use_memo(move || Some(value()));
    let label =
        AccessibleName::try_from(param.name.as_str()).unwrap_or(name!("Boolean parameter value"));
    let need = if param.required { ", required" } else { "" };
    rsx! { Field { label: rsx! { "{param.name}" }, hint: rsx! { "{param.description} ({param.kind.label()}{need})" },
        match param.kind {
            ParamKind::Boolean => rsx! { Select { label, value: ReadSignal::from(selected),
                options: vec![SelectChoice::new("", if param.required { "Choose a value" } else { "Not set" }), SelectChoice::new("true", "Yes"), SelectChoice::new("false", "No")],
                onchange: move |v| oninput.call(v)
            } },
            ParamKind::Integer | ParamKind::Number => rsx! { Input { r#type: InputType::Number, step: if param.kind == ParamKind::Integer { "1" } else { "any" }, value: ReadSignal::from(value), oninput: move |v| oninput.call(v) } },
            ParamKind::String => rsx! { Input { value: ReadSignal::from(value), oninput: move |v| oninput.call(v) } },
            ParamKind::Array | ParamKind::Object => rsx! { Text { tone: TextTone::Muted, "This trigger needs a structured argument. Use agent206 schedule add --trigger to configure it." } },
        }
    } }
}
