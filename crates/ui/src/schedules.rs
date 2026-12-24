//! Schedules: triggers, which act for an agent on a project (TRG-092), and
//! the scheduled messages, heartbeat checks and extension checks that send to
//! one conversation, until they become triggers (TRG-100). The same gateway
//! commands as `agent206 trigger` and `agent206 schedule`; neither carries
//! authority of its own.
use crate::{PageFrame, State};
use a206_core::{Job, Snapshot, messengers::post_destinations, scheduled::form::post_choices};
use fc_dioxus::prelude::*;
use uuid::Uuid;
mod controls;
mod form;
mod history;
mod job;
mod trigger_form;
mod triggers;
use form::AddJob;
use job::JobCard;

/// The value the "Post replies to" field uses for no destination.
const NOWHERE: &str = "";

/// Choices for where a run's reply is posted.
fn delivery_choices(destinations: &[String], current: Option<&str>) -> Vec<SelectChoice> {
    post_choices(destinations, current)
        .into_iter()
        .map(|(to, label)| SelectChoice::new(to.unwrap_or_else(|| NOWHERE.to_owned()), label))
        .collect()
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
