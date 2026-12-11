//! Triggers on the Schedules page (TRG-092): rules that act for an agent on
//! a clock, after a heartbeat or extension check, or when a ticket changes.
//! They live in the gateway's database, not the snapshot, so the list is
//! read fresh and follows every change the gateway records.
use super::{delivery, describe, show_time, show_value, trigger_form::AddTrigger};
use crate::{
    State, call, dispatch,
    error::ErrorNotice,
    forms::PageSection,
    fresh::{Fresh, Read, unexpected, use_fresh, use_fresh_read},
    route::Route,
};
use a206_core::{
    Command, ErrorReport, PluginSummary, Reply, Snapshot,
    triggers::{
        Firing, FiringOutcome, MAX_FIRINGS, TicketChangeKind, TicketFilter, Trigger, TriggerAction,
        TriggerAuthor, TriggerSource,
    },
};
use fc_dioxus::prelude::*;
use jiff::tz::TimeZone;
use std::collections::BTreeMap;
use uuid::Uuid;

/// Pages read before the list stops: far past the most triggers a gateway
/// keeps, so a gateway that kept answering would not loop forever.
const MOST_PAGES: usize = 64;

/// Every trigger the gateway keeps, oldest first, page by page.
fn read_all() -> Read<Vec<Trigger>> {
    Box::pin(async move {
        let mut all = Vec::new();
        let mut after = None;
        for _ in 0..MOST_PAGES {
            match call(Command::Triggers {
                project: None,
                after,
            })
            .await?
            {
                Reply::Triggers(page) => {
                    all.extend(page.triggers);
                    match page.next {
                        Some(next) => after = Some(next),
                        None => return Ok(all),
                    }
                }
                Reply::Error(report) => return Err(report),
                _ => return Err(unexpected("the triggers")),
            }
        }
        Err(unexpected("a last page of triggers"))
    })
}

/// What a trigger's card names by ID: projects, conversations and
/// extensions, as the snapshot has them now.
#[derive(Clone, PartialEq, Default)]
pub(super) struct Names {
    projects: BTreeMap<Uuid, String>,
    conversations: BTreeMap<Uuid, String>,
    plugins: Vec<PluginSummary>,
}
impl Names {
    pub(super) fn of(snapshot: &Snapshot) -> Self {
        Self {
            projects: snapshot
                .projects
                .iter()
                .map(|p| (p.id, p.name.clone()))
                .collect(),
            conversations: snapshot
                .threads
                .iter()
                .map(|t| (t.id, t.title.clone()))
                .collect(),
            plugins: snapshot.plugins.clone(),
        }
    }
    fn project(&self, id: Uuid) -> String {
        self.projects
            .get(&id)
            .cloned()
            .unwrap_or_else(|| "a project that no longer exists".to_owned())
    }
}

/// What a ticket change is called in a sentence.
fn change_label(kind: &TicketChangeKind) -> String {
    match kind {
        TicketChangeKind::Opened => "opened".to_owned(),
        TicketChangeKind::Closed => "closed".to_owned(),
        TicketChangeKind::Commented => "commented on".to_owned(),
        TicketChangeKind::StatusChanged(status) => format!("moved to {}", status.label()),
    }
}

/// What makes a trigger fire, in words.
pub(super) fn describe_source(source: &TriggerSource, plugins: &[PluginSummary]) -> String {
    let zone = TimeZone::system();
    match source {
        TriggerSource::Clock { schedule } => describe(schedule, &zone),
        TriggerSource::Heartbeat { schedule } => {
            format!("{}, after reading HEARTBEAT.md", describe(schedule, &zone))
        }
        TriggerSource::ExtensionCheck {
            schedule,
            extension,
            check,
            ..
        } => {
            let name = plugins
                .iter()
                .find(|p| p.id == *extension)
                .map_or(extension.as_str(), |p| p.name.as_str());
            format!(
                "{}, when the check “{check}” of {name} fires",
                describe(schedule, &zone)
            )
        }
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

/// How a firing went, as a badge.
pub(super) fn firing_outcome(
    outcome: &FiringOutcome,
    source: &TriggerSource,
) -> (BadgeTone, &'static str) {
    let heartbeat = matches!(source, TriggerSource::Heartbeat { .. });
    match outcome {
        FiringOutcome::Running => (BadgeTone::Info, "Running"),
        FiringOutcome::Quiet if matches!(source, TriggerSource::ExtensionCheck { .. }) => {
            (BadgeTone::Neutral, "Did not fire")
        }
        FiringOutcome::Quiet if heartbeat => (BadgeTone::Success, "Nothing needed attention"),
        FiringOutcome::Quiet => (BadgeTone::Neutral, "Nothing to do"),
        FiringOutcome::Opened { .. } => (BadgeTone::Accent, "Opened a ticket"),
        FiringOutcome::Updated { .. } => (BadgeTone::Accent, "Commented on its ticket"),
        // A heartbeat that does not answer HEARTBEAT_OK found something.
        FiringOutcome::Complete if heartbeat => (BadgeTone::Warning, "Needs attention"),
        FiringOutcome::Complete => (BadgeTone::Success, "Complete"),
        FiringOutcome::Failed(_) => (BadgeTone::Danger, "Failed"),
        FiringOutcome::Cancelled => (BadgeTone::Neutral, "Cancelled"),
        FiringOutcome::Refused(_) => (BadgeTone::Warning, "Refused"),
        FiringOutcome::Unrecorded => (BadgeTone::Neutral, "Ended; result not recorded"),
    }
}

/// The page's triggers, with the form that adds one.
#[component]
pub(super) fn TriggersSection() -> Element {
    let triggers = use_fresh_read(true, read_all);
    let names = crate::use_snapshot(Names::of);
    let mut adding = use_signal(|| false);
    let listed = triggers.value.read();
    rsx! { PageSection { title: "Triggers", note: "Act for an agent on a project: open a ticket for it, or message one of its conversations. Each firing is checked against the agent's staffing at that moment.".to_string(),
        actions: rsx! { Button { size: ButtonSize::Sm, variant: ButtonVariant::Primary, aria_haspopup: "dialog", onclick: move |_| adding.set(true),
            Icon { name: IconName::Plus, size: IconSize::Sm } "Add a trigger" } },
        if let Some(report) = (triggers.failure)() { ErrorNotice { report, title: "Triggers unavailable".to_string() } }
        match listed.as_ref() {
            None => rsx! { Text { tone: TextTone::Muted, role: "status", "Loading triggers…" } },
            Some(list) if list.is_empty() => rsx! { EmptyState { compact: true, title: rsx! { "No triggers" }, body: rsx! { "Triggers appear here, whether you add them or an agent does with your approval." } } },
            Some(list) => rsx! {
                for trigger in sorted(list) {
                    TriggerCard { key: "{trigger.id}", trigger: trigger.clone(), names: names() }
                }
            },
        }
        if adding() { AddTrigger { onclose: move |_| adding.set(false) } }
    } }
}

/// Soonest first; triggers that wait for ticket changes next; paused and
/// finished ones last.
fn sorted(list: &[Trigger]) -> Vec<&Trigger> {
    let mut list: Vec<&Trigger> = list.iter().collect();
    list.sort_by_key(|t| {
        let waits = t.enabled && t.next.is_none() && t.source.schedule().is_none();
        (
            !t.enabled || (t.next.is_none() && !waits),
            t.next.is_none(),
            t.next,
            t.name.clone(),
        )
    });
    list
}

/// One trigger: what fires it, what it does for whom, how its latest firing
/// went, and its controls.
/// Whether `trigger` ran out of times: a one-time schedule that the
/// gateway fired at its time and then paused. Read from what the gateway
/// recorded, never this machine's clock, so Resume is hidden only once the
/// gateway would refuse it.
pub(super) fn ran_out(trigger: &Trigger) -> bool {
    let Some(a206_core::Schedule::At { at }) = trigger.source.schedule() else {
        return false;
    };
    !trigger.enabled
        && trigger
            .last
            .as_ref()
            .is_some_and(|last| last.due == Some(*at))
}

#[component]
fn TriggerCard(trigger: Trigger, names: Names) -> Element {
    let id = trigger.id;
    let done = ran_out(&trigger);
    let history = use_signal(|| false);
    let author = match &trigger.author {
        TriggerAuthor::User => "Added by you".to_owned(),
        TriggerAuthor::Agent(agent) => format!("Added by {agent}, with your approval"),
    };
    let kind = match &trigger.source {
        TriggerSource::Clock { .. } => None,
        TriggerSource::Heartbeat { .. } => Some("Heartbeat check"),
        TriggerSource::ExtensionCheck { .. } => Some("Extension check"),
        TriggerSource::TicketEvent { .. } => Some("Ticket changes"),
    };
    rsx! { Card {
        CardHeader { CardTitle { "{trigger.name}" } CardSubtitle { "{describe_source(&trigger.source, &names.plugins)}" } }
        CardBody {
            Cluster {
                if trigger.enabled { Badge { tone: BadgeTone::Accent, "Active" } } else if done { Badge { "Done" } } else { Badge { "Paused" } }
                if let Some(kind) = kind { Badge { "{kind}" } }
                Text { tag: HtmlTag::Span, tone: TextTone::Muted, "{author}" }
            }
            p { "For {trigger.agent} on {names.project(trigger.project)}" }
            TriggerDoes { trigger: trigger.clone(), names: names.clone() }
            TriggerTiming { trigger: trigger.clone() }
            if history() { FiringHistory { trigger: trigger.clone() } }
        }
        CardFooter { TriggerActions { id, enabled: trigger.enabled, done, history } }
    } }
}

/// What a firing does: the ticket it opens, or the message it sends where.
#[component]
fn TriggerDoes(trigger: Trigger, names: Names) -> Element {
    match &trigger.action {
        TriggerAction::OpenTicket { template, coalesce } => rsx! {
            p { "Opens a ticket for the agent: “{template.title}”" }
            if *coalesce { Text { tone: TextTone::Muted, "While that ticket is open, a later firing comments on it instead." } }
        },
        TriggerAction::SendMessage {
            conversation,
            text,
            deliver_to,
        } => rsx! {
            p { "Messages " match names.conversations.get(conversation) {
                Some(title) => rsx! { LinkButton { size: ButtonSize::Sm, variant: ButtonVariant::Ghost, href: Route::Chat { id: *conversation, split: None, message: None }.to_string(), "{title}" } },
                None => rsx! { Text { tag: HtmlTag::Span, tone: TextTone::Muted, "a conversation that no longer exists" } },
            } }
            if !text.is_empty() { blockquote { class: "a206-quote", "{text}" } }
            if let TriggerSource::ExtensionCheck { args, .. } = &trigger.source && !args.is_empty() {
                DescriptionList { for (name, value) in args.iter() { DescriptionItem { key: "{name}", term: rsx! { "{name}" }, "{show_value(value)}" } } }
            }
            if let Some(to) = deliver_to { Text { tone: TextTone::Muted, "Replies are also posted to {to}." } }
        },
    }
}

/// When it fires next, and how its latest firing went.
#[component]
fn TriggerTiming(trigger: Trigger) -> Element {
    let zone = TimeZone::system();
    let timed = trigger.source.schedule().is_some();
    rsx! {
        Text { tone: TextTone::Muted, match (trigger.enabled, trigger.next) {
            (true, Some(next)) => format!("Next: {}", show_time(next, &zone)),
            (false, _) => "Paused; resuming skips the times it missed.".to_owned(),
            (true, None) if timed => "It will not fire again.".to_owned(),
            (true, None) => "Waiting for a ticket change.".to_owned(),
        } }
        if let Some(last) = &trigger.last {
            { let (tone, label) = firing_outcome(&last.outcome, &trigger.source); rsx! {
                Cluster { Text { tag: HtmlTag::Span, tone: TextTone::Muted, "Latest firing {show_time(last.at, &zone)}" } Badge { tone, "{label}" } }
            } }
            FiringFailures { firing: last.clone(), refused: "The latest firing was refused", failed: "The latest firing failed" }
        }
    }
}

/// Why a firing was refused or failed, or its reply not posted.
#[component]
fn FiringFailures(firing: Firing, refused: &'static str, failed: &'static str) -> Element {
    rsx! {
        match firing.outcome {
            FiringOutcome::Refused(report) => rsx! { ErrorNotice { report, title: refused.to_string() } },
            FiringOutcome::Failed(report) => rsx! { ErrorNotice { report, title: failed.to_string() } },
            _ => rsx! {},
        }
        if let Some(a206_core::Delivery::Failed(report)) = firing.delivery { ErrorNotice { report, title: "The reply was not posted".to_string() } }
    }
}

/// Pause or resume (unless its one time has passed), fire now, show the
/// history, remove.
#[component]
fn TriggerActions(id: Uuid, enabled: bool, done: bool, history: Signal<bool>) -> Element {
    let state = use_context::<State>();
    let mut history = history;
    rsx! {
        if !done { Button { variant: ButtonVariant::Secondary, onclick: move |_| dispatch(state, Command::SetTriggerEnabled { id, enabled: !enabled }), if enabled { "Pause" } else { "Resume" } } }
        Button { variant: ButtonVariant::Secondary, onclick: move |_| dispatch(state, Command::FireTrigger { id }), "Fire now" }
        Button { variant: ButtonVariant::Ghost, onclick: move |_| history.toggle(), if history() { "Hide firings" } else { "Firings" } }
        Button { variant: ButtonVariant::Ghost, onclick: move |_| dispatch(state, Command::RemoveTrigger { id }), "Remove" }
    }
}

fn decode_firings(reply: Reply) -> Result<Vec<Firing>, ErrorReport> {
    match reply {
        Reply::TriggerFirings(firings) => Ok(firings),
        Reply::Error(report) => Err(report),
        _ => Err(unexpected("the trigger's firings")),
    }
}

/// A trigger's latest firings, newest first, as the gateway keeps them; read
/// again whenever the gateway records a change.
#[component]
fn FiringHistory(trigger: Trigger) -> Element {
    let id = trigger.id;
    let firings: Fresh<Vec<Firing>> =
        use_fresh(true, move || Command::TriggerFirings { id }, decode_firings);
    let zone = TimeZone::system();
    let shown = firings.value.read();
    rsx! { Stack {
        if let Some(report) = (firings.failure)() { ErrorNotice { report, title: "Firings unavailable".to_string() } }
        match shown.as_ref() {
            None => rsx! { Text { tone: TextTone::Muted, role: "status", "Loading firings…" } },
            Some(list) if list.is_empty() => rsx! { Text { tone: TextTone::Muted, "It has not fired yet." } },
            Some(list) => rsx! {
                Text { tone: TextTone::Muted, "The gateway keeps the latest {MAX_FIRINGS} firings of each trigger, newest first." }
                Stack { tag: HtmlTag::Ul,
                    for firing in list.iter().cloned() {
                        li { key: "{firing.id}",
                            { let (tone, label) = firing_outcome(&firing.outcome, &trigger.source); rsx! {
                                Cluster {
                                    span { "{show_time(firing.at, &zone)}" }
                                    Badge { tone, "{label}" }
                                    if firing.by_hand { Text { tag: HtmlTag::Span, tone: TextTone::Muted, "fired by hand" } }
                                    if let Some(late) = firing.late_by().filter(|late| *late > 0) { Text { tag: HtmlTag::Span, tone: TextTone::Muted, "{a206_core::schedule::format_interval(late)} late" } }
                                    if let Some(posted) = &firing.delivery { { let (tone, label) = delivery(posted); rsx! { Badge { tone, "{label}" } } } }
                                }
                            } }
                            FiringFailures { firing: firing.clone(), refused: "Refused", failed: "Failed" }
                        }
                    }
                }
            },
        }
    } }
}
