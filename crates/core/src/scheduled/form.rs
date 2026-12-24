//! The rules of the forms that add and edit triggers and scheduled
//! messages: what each choice is called, and what the answers make. The
//! gateway checks everything again.
use crate::extension::{Args, ParamKind, ParamSpec, TriggerSpec, Value};
use crate::schedule::{Schedule, ScheduleInputError, parse_interval, parse_local};
use crate::tickets::{TicketKind, TicketPriority, TicketStatus};
use crate::triggers::{
    TicketChangeKind, TicketFilter, TicketTemplate, Trigger, TriggerAction, TriggerDraft,
    TriggerSource,
};
use crate::{Id, JobKind, PluginSummary, Snapshot};
use jiff::{Timestamp, civil::Time, tz::TimeZone};
use std::collections::{BTreeMap, BTreeSet};

/// How a schedule repeats, as a form offers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Repeats {
    Once,
    Every,
    Daily,
    Weekly,
    Cron,
}
impl Repeats {
    pub const ALL: [Self; 5] = [
        Self::Once,
        Self::Every,
        Self::Daily,
        Self::Weekly,
        Self::Cron,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Once => "Once",
            Self::Every => "On an interval",
            Self::Daily => "Daily",
            Self::Weekly => "Weekly",
            Self::Cron => "Custom cron (advanced)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntervalUnit {
    Seconds,
    Minutes,
    Hours,
    Days,
    Weeks,
}
impl IntervalUnit {
    pub const ALL: [Self; 5] = [
        Self::Seconds,
        Self::Minutes,
        Self::Hours,
        Self::Days,
        Self::Weeks,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Seconds => "Seconds",
            Self::Minutes => "Minutes",
            Self::Hours => "Hours",
            Self::Days => "Days",
            Self::Weeks => "Weeks",
        }
    }
    /// One of these, or several, inside a sentence.
    pub(super) fn words(self, n: u64) -> String {
        let one = match self {
            Self::Seconds => "second",
            Self::Minutes => "minute",
            Self::Hours => "hour",
            Self::Days => "day",
            Self::Weeks => "week",
        };
        match n {
            1 => one.to_owned(),
            n => format!("{n} {one}s"),
        }
    }
    /// The longest of these that `seconds` is a whole number of, and that
    /// number.
    pub(super) fn of(seconds: u64) -> (u64, Self) {
        Self::ALL
            .into_iter()
            .rev()
            .find(|unit| seconds > 0 && seconds.is_multiple_of(unit.seconds()))
            .map_or((seconds, Self::Seconds), |unit| {
                (seconds / unit.seconds(), unit)
            })
    }
    fn seconds(self) -> u64 {
        match self {
            Self::Seconds => 1,
            Self::Minutes => 60,
            Self::Hours => 3_600,
            Self::Days => 86_400,
            Self::Weeks => 604_800,
        }
    }
    /// `amount` of these as [`parse_interval`] reads it, if that is a whole
    /// number and at least the minute the gateway asks for.
    pub fn duration(self, amount: &str) -> Option<String> {
        let amount = amount.trim();
        if amount.is_empty() || !amount.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        if amount.parse::<u64>().ok()?.checked_mul(self.seconds())? < 60 {
            return None;
        }
        let suffix = match self {
            Self::Seconds => "s",
            Self::Minutes => "m",
            Self::Hours => "h",
            Self::Days => "d",
            Self::Weeks => "w",
        };
        Some(format!("{amount}{suffix}"))
    }
}

/// The days of a week as cron numbers them, Monday first.
pub const WEEKDAYS: [(u8, &str); 7] = [
    (1, "Monday"),
    (2, "Tuesday"),
    (3, "Wednesday"),
    (4, "Thursday"),
    (5, "Friday"),
    (6, "Saturday"),
    (0, "Sunday"),
];

/// The cron expression for `time` on `days`, or on every day. Incomplete
/// calendar values make none, rather than a different schedule.
pub fn calendar_expression(time: &str, days: Option<&[u8]>) -> Option<String> {
    let clock = time.trim().parse::<Time>().ok()?;
    if clock.second() != 0 || clock.subsec_nanosecond() != 0 {
        return None;
    }
    let weekdays = match days {
        None => "*".to_owned(),
        Some([]) => return None,
        Some(days) if days.iter().all(|day| *day <= 6) => {
            let mut days = days.to_vec();
            days.sort_unstable();
            days.dedup();
            days.iter().map(u8::to_string).collect::<Vec<_>>().join(",")
        }
        Some(_) => return None,
    };
    Some(format!(
        "{} {} * * {weekdays}",
        clock.minute(),
        clock.hour()
    ))
}

/// The time and the days, Sunday being 0, of an expression that means one
/// time of day on some days of every week. `None` for any other.
pub fn calendar(expression: &str) -> Option<(Time, BTreeSet<u8>)> {
    let fields: Vec<_> = expression.split_whitespace().collect();
    let [minute, hour, "*", "*", days] = fields[..] else {
        return None;
    };
    let clock = Time::new(hour.parse().ok()?, minute.parse().ok()?, 0, 0).ok()?;
    if days == "*" {
        return Some((clock, (0..7).collect()));
    }
    let mut chosen = BTreeSet::new();
    for part in days.split(',') {
        let (first, last) = part.split_once('-').unwrap_or((part, part));
        let (first, last): (u8, u8) = (first.parse().ok()?, last.parse().ok()?);
        if first > last || last > 7 {
            return None;
        }
        // Cron calls Sunday both 0 and 7.
        chosen.extend((first..=last).map(|day| day % 7));
    }
    Some((clock, chosen))
}

/// What a form's schedule fields hold. Every way to repeat keeps its own
/// values, so switching back and forth loses nothing typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timing {
    pub repeats: Repeats,
    /// The date and time of a schedule that runs once.
    pub date: String,
    pub time: String,
    /// The time zone of every kind but an interval; empty for the gateway's.
    pub zone: String,
    pub every: String,
    pub unit: IntervalUnit,
    /// The time of day of a daily or weekly schedule.
    pub clock: String,
    pub days: Vec<u8>,
    pub cron: String,
}
impl Timing {
    /// What a form for a new schedule starts with, for someone in `zone`.
    /// The form shows the zone, so it is never assumed.
    pub fn new(zone: &TimeZone) -> Self {
        Self {
            repeats: Repeats::Daily,
            date: String::new(),
            time: String::new(),
            zone: zone.iana_name().unwrap_or_default().to_owned(),
            every: "1".to_owned(),
            unit: IntervalUnit::Days,
            clock: "09:00".to_owned(),
            days: vec![1, 2, 3, 4, 5],
            cron: String::new(),
        }
    }

    /// What a form that edits `schedule` starts with.
    pub fn of(schedule: &Schedule, zone: &TimeZone) -> Self {
        let mut timing = Self::new(zone);
        match schedule {
            Schedule::At { at } => {
                timing.repeats = Repeats::Once;
                if timing.zone.is_empty() {
                    timing.zone = "UTC".to_owned();
                }
                let named = TimeZone::get(&timing.zone).ok();
                let at = i64::try_from(*at)
                    .ok()
                    .and_then(|at| Timestamp::from_second(at).ok());
                if let (Some(zone), Some(at)) = (named, at) {
                    let at = at.to_zoned(zone);
                    timing.date = at.date().to_string();
                    timing.time = at.strftime("%H:%M").to_string();
                }
            }
            // The gateway keeps none of these; it counts from its own clock.
            Schedule::In { .. } => timing.repeats = Repeats::Once,
            Schedule::Every { seconds, .. } => {
                let (every, unit) = IntervalUnit::of(*seconds);
                timing.repeats = Repeats::Every;
                timing.unit = unit;
                timing.every = every.to_string();
            }
            Schedule::Cron { expression, zone } => {
                timing.zone = zone.clone().unwrap_or_default();
                timing.cron = expression.clone();
                match calendar(expression) {
                    Some((clock, days)) => {
                        timing.clock = clock.strftime("%H:%M").to_string();
                        timing.repeats = if days.len() == 7 {
                            Repeats::Daily
                        } else {
                            timing.days = days.into_iter().collect();
                            Repeats::Weekly
                        };
                    }
                    None => timing.repeats = Repeats::Cron,
                }
            }
        }
        timing
    }

    /// The schedule the fields describe, or why they cannot be one. `None`
    /// while something is still to be filled in, which is not an error.
    pub fn schedule(&self) -> Option<Result<Schedule, ScheduleInputError>> {
        let expression = match self.repeats {
            Repeats::Once if self.date.trim().is_empty() || self.time.trim().is_empty() => {
                return None;
            }
            Repeats::Once => {
                return Some(
                    parse_local(&self.date, &self.time, &self.zone).map(|at| Schedule::At { at }),
                );
            }
            // The gateway counts the interval from when it accepts the
            // schedule, by its own clock.
            Repeats::Every => {
                let every = self.unit.duration(&self.every)?;
                return Some(parse_interval(&every).map(|seconds| Schedule::Every {
                    seconds,
                    anchor: None,
                }));
            }
            Repeats::Daily => calendar_expression(&self.clock, None)?,
            Repeats::Weekly => calendar_expression(&self.clock, Some(&self.days))?,
            Repeats::Cron => Some(self.cron.trim().to_owned()).filter(|cron| !cron.is_empty())?,
        };
        Some(Ok(Schedule::Cron {
            expression,
            zone: Some(self.zone.trim().to_owned()).filter(|zone| !zone.is_empty()),
        }))
    }

    /// As [`Timing::schedule`], for a form that edits `was`: `was` itself
    /// while the fields still say the same, so saving other changes does
    /// not move when it is due.
    pub fn revised(
        &self,
        was: &Schedule,
        zone: &TimeZone,
    ) -> Option<Result<Schedule, ScheduleInputError>> {
        let says = |timing: &Self| timing.schedule().and_then(Result::ok);
        if *self == Self::of(was, zone)
            || says(self).is_some_and(|now| Some(now) == says(&Self::of(was, zone)))
        {
            return Some(Ok(was.clone()));
        }
        self.schedule()
    }
}

/// Every time zone this machine knows, with `current` among them.
pub fn zones(current: &str) -> Vec<String> {
    let mut zones: Vec<_> = jiff::tz::db()
        .available()
        .map(|zone| zone.to_string())
        .collect();
    if !current.is_empty() && !zones.iter().any(|zone| zone == current) {
        zones.insert(0, current.to_owned());
    }
    zones
}

/// Where a run's reply can be posted: nowhere, each destination `offered`
/// now, and the `current` one if it no longer is.
pub fn post_choices(offered: &[String], current: Option<&str>) -> Vec<(Option<String>, String)> {
    let mut choices = vec![(None, "Nowhere".to_owned())];
    choices.extend(offered.iter().map(|to| (Some(to.clone()), to.clone())));
    if let Some(current) = current.filter(|current| !offered.iter().any(|to| to == current)) {
        let label = format!("{current} (no longer configured)");
        choices.push((Some(current.to_owned()), label));
    }
    choices
}

/// Why an argument typed into a form cannot be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ArgInputError {
    #[error("{0} is required")]
    Missing(String),
    #[error("{name} must be {}", kind.label())]
    Kind { name: String, kind: ParamKind },
    #[error(
        "{0} takes a list or table; schedule this trigger with `agent206 schedule add --trigger`"
    )]
    Structured(String),
}

/// Whether a form has a field for a parameter of `kind`.
pub fn writable(kind: ParamKind) -> bool {
    !matches!(kind, ParamKind::Array | ParamKind::Object)
}

/// The arguments the form's fields give an extension check, by its declared
/// kinds. Empty fields are left out.
pub fn check_args(
    params: &[ParamSpec],
    inputs: &BTreeMap<String, String>,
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

/// What a scheduled message sends.
#[derive(Debug, Clone, PartialEq)]
pub enum Sends {
    Message,
    Heartbeat,
    Trigger {
        extension: String,
        spec: TriggerSpec,
    },
}
impl Sends {
    /// The choice's value in its field.
    pub fn key(&self) -> String {
        match self {
            Self::Message => "message".into(),
            Self::Heartbeat => "heartbeat".into(),
            // Extension ids hold no `/`.
            Self::Trigger { extension, spec } => format!("trigger/{extension}/{}", spec.name),
        }
    }
    /// The job this makes, with the arguments `inputs` give a check.
    pub fn job(&self, inputs: &BTreeMap<String, String>) -> Result<JobKind, ArgInputError> {
        Ok(match self {
            Self::Message => JobKind::Message,
            Self::Heartbeat => JobKind::Heartbeat,
            Self::Trigger { extension, spec } => JobKind::Trigger {
                args: check_args(&spec.params, inputs)?,
                extension: extension.clone(),
                trigger: spec.name.clone(),
            },
        })
    }
}

/// Each trigger of an enabled extension, with the extension that has it.
fn offered(plugins: &[PluginSummary]) -> impl Iterator<Item = (&PluginSummary, &TriggerSpec)> {
    let enabled = plugins.iter().filter(|plugin| plugin.enabled);
    enabled.flat_map(|plugin| plugin.triggers.iter().map(move |spec| (plugin, spec)))
}

/// What a job can send: a message, a heartbeat check, and each trigger of an
/// enabled extension, labelled with the extension's name.
pub fn send_choices(plugins: &[PluginSummary]) -> Vec<(Sends, String)> {
    let mut choices = vec![
        (Sends::Message, "A message".to_owned()),
        (
            Sends::Heartbeat,
            "A heartbeat check (HEARTBEAT.md)".to_owned(),
        ),
    ];
    choices.extend(offered(plugins).map(|(plugin, spec)| {
        let sends = Sends::Trigger {
            extension: plugin.id.clone(),
            spec: spec.clone(),
        };
        let label = format!("A trigger check: {} “{}”", plugin.name, spec.name);
        (sends, label)
    }));
    choices
}

/// What makes a trigger fire.
#[derive(Debug, Clone, PartialEq)]
pub enum Fires {
    Clock,
    Heartbeat,
    Check {
        extension: String,
        spec: TriggerSpec,
    },
    TicketChange,
}
impl Fires {
    /// The choice's value in its field.
    pub fn key(&self) -> String {
        match self {
            Self::Clock => "clock".into(),
            Self::Heartbeat => "heartbeat".into(),
            // Extension ids hold no `/`.
            Self::Check { extension, spec } => format!("check/{extension}/{}", spec.name),
            Self::TicketChange => "ticket".into(),
        }
    }
    /// Whether it fires on a schedule.
    pub fn timed(&self) -> bool {
        !matches!(self, Self::TicketChange)
    }
    /// Whether it first reads something that decides whether to act.
    pub fn checks(&self) -> bool {
        matches!(self, Self::Heartbeat | Self::Check { .. })
    }
}

/// What can fire a trigger: a clock, a heartbeat check, each trigger of an
/// enabled extension, or a ticket change; and what fires it now, though its
/// extension may offer that no more.
pub fn fire_choices(plugins: &[PluginSummary], current: &Fires) -> Vec<(Fires, String)> {
    let mut choices = vec![
        (Fires::Clock, "On a schedule".to_owned()),
        (
            Fires::Heartbeat,
            "On a schedule, after reading HEARTBEAT.md".to_owned(),
        ),
    ];
    choices.extend(offered(plugins).map(|(plugin, spec)| {
        let fires = Fires::Check {
            extension: plugin.id.clone(),
            spec: spec.clone(),
        };
        let label = format!("On a schedule, when {} “{}” fires", plugin.name, spec.name);
        (fires, label)
    }));
    choices.push((Fires::TicketChange, "When a ticket changes".to_owned()));
    if let Fires::Check { extension, spec } = current
        && !choices
            .iter()
            .any(|(fires, _)| fires.key() == current.key())
    {
        let name = super::plugin_name(plugins, extension);
        let label = format!(
            "On a schedule, when {name} “{}” fires (not available)",
            spec.name
        );
        choices.push((current.clone(), label));
    }
    choices
}

/// The ways a ticket changes, as they follow "When a ticket is".
pub fn ticket_changes() -> Vec<(TicketChangeKind, String)> {
    let moves = TicketStatus::ALL.into_iter();
    [
        TicketChangeKind::Opened,
        TicketChangeKind::Commented,
        TicketChangeKind::Closed,
    ]
    .into_iter()
    .chain(moves.map(TicketChangeKind::StatusChanged))
    .map(|kind| {
        (
            kind,
            crate::words::sentence_case(&super::change_label(&kind)),
        )
    })
    .collect()
}

/// What a trigger does when it fires.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Does {
    OpenTicket,
    Message,
}
impl Does {
    pub const ALL: [Self; 2] = [Self::OpenTicket, Self::Message];
    pub fn label(self) -> &'static str {
        match self {
            Self::OpenTicket => "Open a ticket for the agent",
            Self::Message => "Message one of its conversations",
        }
    }
}

/// A trigger form's answers, apart from its schedule.
#[derive(Debug, Clone, PartialEq)]
pub struct Answers {
    pub name: String,
    pub project: Option<Id>,
    pub agent: Option<String>,
    pub fires: Fires,
    /// What was typed for an extension check's parameters, by name.
    pub inputs: BTreeMap<String, String>,
    /// The arguments of the trigger edited. One stays exactly as it was, an
    /// integer where a number may be a fraction for one, as long as its field
    /// says the same or no field can show it.
    pub args: Args,
    pub changes: BTreeSet<TicketChangeKind>,
    pub filter: TicketFilter,
    pub does: Does,
    pub template: TicketTemplate,
    pub coalesce: bool,
    pub conversation: Option<Id>,
    pub text: String,
    pub deliver_to: Option<String>,
}
impl Default for Answers {
    fn default() -> Self {
        Self {
            name: String::new(),
            project: None,
            agent: None,
            fires: Fires::Clock,
            inputs: BTreeMap::new(),
            args: Args::new(),
            changes: [TicketChangeKind::Opened].into(),
            filter: TicketFilter::default(),
            does: Does::OpenTicket,
            template: TicketTemplate {
                kind: TicketKind::Task,
                title: String::new(),
                brief: String::new(),
                acceptance: Vec::new(),
                priority: TicketPriority::Normal,
                parent: None,
                links: Vec::new(),
            },
            coalesce: true,
            conversation: None,
            text: String::new(),
            deliver_to: None,
        }
    }
}

/// Why a form's answers do not make a trigger yet.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Incomplete {
    #[error("Give it a name.")]
    Name,
    #[error("Choose a project and an agent staffed on it.")]
    Target,
    #[error("Say when it fires.")]
    Unscheduled,
    #[error("{0}")]
    Schedule(String),
    #[error("{0}")]
    Argument(#[from] ArgInputError),
    #[error("Choose at least one ticket change.")]
    Changes,
    #[error("Give the ticket a title.")]
    Title,
    #[error("Choose one of the agent's conversations.")]
    Conversation,
    #[error("Write the message.")]
    Text,
}

impl Answers {
    /// What a form that edits `trigger` starts with.
    pub fn of(trigger: &Trigger, plugins: &[PluginSummary]) -> Self {
        let mut answers = Self {
            name: trigger.name.clone(),
            project: Some(trigger.project),
            agent: Some(trigger.agent.clone()),
            ..Self::default()
        };
        match &trigger.source {
            TriggerSource::Clock { .. } => {}
            TriggerSource::Heartbeat { .. } => answers.fires = Fires::Heartbeat,
            TriggerSource::ExtensionCheck {
                extension,
                check,
                args,
                ..
            } => {
                let known = plugins
                    .iter()
                    .filter(|plugin| plugin.id == *extension)
                    .flat_map(|plugin| &plugin.triggers)
                    .find(|spec| spec.name == *check);
                for (name, value) in args {
                    let param =
                        known.and_then(|spec| spec.params.iter().find(|param| param.name == *name));
                    // The extension takes it no more.
                    if known.is_some() && param.is_none() {
                        continue;
                    }
                    if param.is_some_and(|param| writable(param.kind)) {
                        let written = super::show_value(value);
                        answers.inputs.insert(name.clone(), written);
                    }
                    answers.args.insert(name.clone(), value.clone());
                }
                answers.fires = Fires::Check {
                    extension: extension.clone(),
                    spec: known.cloned().unwrap_or_else(|| TriggerSpec {
                        name: check.clone(),
                        description: String::new(),
                        capabilities: Default::default(),
                        params: Vec::new(),
                        side_effects: false,
                        whole_output: false,
                    }),
                };
            }
            TriggerSource::TicketEvent { on, filter } => {
                answers.fires = Fires::TicketChange;
                answers.changes = on.clone();
                answers.filter = filter.clone();
            }
        }
        match &trigger.action {
            TriggerAction::OpenTicket { template, coalesce } => {
                answers.template = template.clone();
                answers.coalesce = *coalesce;
            }
            TriggerAction::SendMessage {
                conversation,
                text,
                deliver_to,
            } => {
                answers.does = Does::Message;
                answers.conversation = Some(*conversation);
                answers.text = text.clone();
                answers.deliver_to = deliver_to.clone();
            }
        }
        answers
    }

    /// Fire on something else, which the arguments so far are not for.
    pub fn fire_on(&mut self, fires: Fires) {
        self.fires = fires;
        self.inputs.clear();
        self.args.clear();
    }

    /// What is still missing for a trigger that fires on `schedule`.
    pub fn gaps(&self, schedule: Option<&Result<Schedule, ScheduleInputError>>) -> Vec<Incomplete> {
        let unnamed = self.name.trim().is_empty();
        let aimless = self.project.is_none() || self.agent.is_none();
        unnamed
            .then_some(Incomplete::Name)
            .into_iter()
            .chain(aimless.then_some(Incomplete::Target))
            .chain(self.source(schedule).err())
            .chain(self.action().err())
            .collect()
    }

    /// The draft these make with `schedule`, or what is missing first.
    pub fn draft(
        &self,
        schedule: Option<&Result<Schedule, ScheduleInputError>>,
    ) -> Result<TriggerDraft, Incomplete> {
        if let Some(gap) = self.gaps(schedule).into_iter().next() {
            return Err(gap);
        }
        Ok(TriggerDraft {
            name: self.name.trim().to_owned(),
            project: self.project.ok_or(Incomplete::Target)?,
            agent: self.agent.clone().ok_or(Incomplete::Target)?,
            source: self.source(schedule)?,
            action: self.action()?,
        })
    }

    fn source(
        &self,
        schedule: Option<&Result<Schedule, ScheduleInputError>>,
    ) -> Result<TriggerSource, Incomplete> {
        let due = || match schedule {
            None => Err(Incomplete::Unscheduled),
            Some(Err(error)) => Err(Incomplete::Schedule(error.to_string())),
            Some(Ok(schedule)) => Ok(schedule.clone()),
        };
        Ok(match &self.fires {
            Fires::Clock => TriggerSource::Clock { schedule: due()? },
            Fires::Heartbeat => TriggerSource::Heartbeat { schedule: due()? },
            Fires::Check { extension, spec } => TriggerSource::ExtensionCheck {
                schedule: due()?,
                extension: extension.clone(),
                check: spec.name.clone(),
                args: self.arguments(spec)?,
            },
            Fires::TicketChange if self.changes.is_empty() => return Err(Incomplete::Changes),
            Fires::TicketChange => TriggerSource::TicketEvent {
                on: self.changes.clone(),
                filter: self.filter.clone(),
            },
        })
    }

    /// The arguments for `spec`: what was typed, and what nobody changed.
    pub fn arguments(&self, spec: &TriggerSpec) -> Result<Args, ArgInputError> {
        let stays = |name: &str, value: &Value| {
            let param = spec.params.iter().find(|param| param.name == name);
            let Some(param) = param.filter(|param| writable(param.kind)) else {
                return true;
            };
            let written = self.inputs.get(name).map_or("", String::as_str);
            written == super::show_value(value)
                && value.kind().is_some_and(|kind| param.kind.accepts(kind))
        };
        let mut same = self.args.clone();
        same.retain(|name, value| stays(name, value));
        let asked: Vec<_> = spec
            .params
            .iter()
            .filter(|param| !same.contains_key(&param.name))
            .cloned()
            .collect();
        let mut args = check_args(&asked, &self.inputs)?;
        args.extend(same);
        Ok(args)
    }

    fn action(&self) -> Result<TriggerAction, Incomplete> {
        match self.does {
            Does::OpenTicket => {
                let title = self.template.title.trim().to_owned();
                if title.is_empty() {
                    return Err(Incomplete::Title);
                }
                Ok(TriggerAction::OpenTicket {
                    template: TicketTemplate {
                        title,
                        ..self.template.clone()
                    },
                    coalesce: self.coalesce,
                })
            }
            Does::Message => {
                let conversation = self.conversation.ok_or(Incomplete::Conversation)?;
                // A check sends what it reports, so its own text may be left out.
                if !self.fires.checks() && self.text.trim().is_empty() {
                    return Err(Incomplete::Text);
                }
                Ok(TriggerAction::SendMessage {
                    conversation,
                    text: self.text.clone(),
                    deliver_to: self.deliver_to.clone(),
                })
            }
        }
    }
}

/// The agents staffed on `project`.
pub fn staffed(snapshot: &Snapshot, project: Option<Id>) -> Vec<String> {
    snapshot
        .staffing
        .iter()
        .filter(|staffing| Some(staffing.project) == project)
        .map(|staffing| staffing.agent.clone())
        .collect()
}

/// `agent`'s conversations on `project`, with their titles.
pub fn agent_conversations(
    snapshot: &Snapshot,
    project: Option<Id>,
    agent: Option<&str>,
) -> Vec<(Id, String)> {
    snapshot
        .threads
        .iter()
        .filter(|thread| {
            thread.project.is_some()
                && thread.project == project
                && thread
                    .agent
                    .as_ref()
                    .is_some_and(|own| Some(own.id.as_str()) == agent && !own.deleted)
        })
        .map(|thread| (thread.id, thread.title.clone()))
        .collect()
}

/// `conversation`, if it is still one of those `offered`: one chosen for
/// another project or agent is no choice for this one.
pub fn still_offered(conversation: Option<Id>, offered: &[(Id, String)]) -> Option<Id> {
    conversation.filter(|id| offered.iter().any(|(offered, _)| offered == id))
}
