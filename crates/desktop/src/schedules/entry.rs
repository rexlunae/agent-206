//! A trigger or a scheduled message, as one list shows them both.
use crate::ui::Tone;
use a206_core::scheduled::{
    Waits, describe, describe_source, firing_outcome, job_next, job_outcome, ran_out, trigger_next,
};
use a206_core::triggers::{Trigger, TriggerSource};
use a206_core::words::party_name;
use a206_core::{Agents, Command, Id, Job, JobKind, Snapshot, tickets::Party};
use future_css_gpui::IconName;
use gpui_kit::SharedString;
use jiff::tz::TimeZone;

#[derive(Clone)]
pub enum Entry {
    Trigger(Box<Trigger>),
    Job(Box<Job>),
}

/// The title of the conversation `id`.
pub fn conversation(id: Id, snapshot: &Snapshot) -> SharedString {
    snapshot.thread(id).map_or_else(
        || "a conversation that is gone".into(),
        |thread| thread.title.clone().into(),
    )
}

/// The name of the project `id`.
pub fn project(id: Id, snapshot: &Snapshot) -> SharedString {
    let project = snapshot.projects.iter().find(|project| project.id == id);
    project.map_or_else(
        || "a project that is gone".into(),
        |project| project.name.clone().into(),
    )
}

/// The name of the agent `id`.
pub fn agent(id: &str, agents: Option<&Agents>) -> SharedString {
    party_name(&Party::Agent(id.to_owned()), agents).into()
}

impl Entry {
    pub fn id(&self) -> Id {
        match self {
            Self::Trigger(trigger) => trigger.id,
            Self::Job(job) => job.id,
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::Trigger(trigger) => &trigger.name,
            Self::Job(job) => &job.name,
        }
    }

    /// What it is, by what sets it off.
    pub fn kind(&self) -> (IconName, &'static str) {
        match self {
            Self::Trigger(trigger) => match trigger.source {
                TriggerSource::Clock { .. } => (IconName::Clock, "Trigger on a schedule"),
                TriggerSource::Heartbeat { .. } => (IconName::Success, "Heartbeat check"),
                TriggerSource::ExtensionCheck { .. } => (IconName::Sparkles, "Extension check"),
                TriggerSource::TicketEvent { .. } => (IconName::Bell, "Trigger on ticket changes"),
            },
            Self::Job(job) => match job.kind {
                JobKind::Message => (IconName::Send, "Scheduled message"),
                JobKind::Heartbeat => (IconName::Success, "Heartbeat check"),
                JobKind::Trigger { .. } => (IconName::Sparkles, "Extension check"),
            },
        }
    }

    /// What sets it off, in words.
    pub fn when(&self, snapshot: &Snapshot) -> String {
        let zone = TimeZone::system();
        match self {
            Self::Trigger(trigger) => describe_source(&trigger.source, &snapshot.plugins, &zone),
            Self::Job(job) => describe(&job.schedule, &zone),
        }
    }

    /// Whom it works for or where it goes, in a few words.
    pub fn to(&self, snapshot: &Snapshot, agents: Option<&Agents>) -> SharedString {
        match self {
            Self::Trigger(trigger) => {
                let agent = agent(&trigger.agent, agents);
                format!("{agent} · {}", project(trigger.project, snapshot)).into()
            }
            Self::Job(job) => conversation(job.thread, snapshot),
        }
    }

    pub fn next(&self) -> Option<u64> {
        match self {
            Self::Trigger(trigger) => trigger.next,
            Self::Job(job) => job.next,
        }
    }

    /// When it is next due, or why it is not, in words.
    pub fn next_words(&self) -> String {
        let zone = TimeZone::system();
        match self {
            Self::Trigger(trigger) => trigger_next(trigger, &zone),
            Self::Job(job) => job_next(job, &zone),
        }
        .unwrap_or_else(str::to_owned)
    }

    pub fn waits(&self) -> Waits {
        match self {
            Self::Trigger(trigger) => Waits::trigger(trigger),
            Self::Job(job) => Waits::job(job),
        }
    }

    pub fn enabled(&self) -> bool {
        match self {
            Self::Trigger(trigger) => trigger.enabled,
            Self::Job(job) => job.enabled,
        }
    }

    /// Whether its one time has come: there is nothing to resume.
    pub fn done(&self) -> bool {
        match self {
            Self::Trigger(trigger) => ran_out(trigger),
            Self::Job(job) => job.enabled && job.next.is_none(),
        }
    }

    /// Whether it is on, off or finished.
    pub fn state(&self) -> (Tone, &'static str) {
        if self.done() {
            (Tone::Neutral, "Finished")
        } else if self.enabled() {
            (Tone::Success, "On")
        } else {
            (Tone::Warning, "Paused")
        }
    }

    /// How it went last.
    pub fn latest(&self) -> Option<(Tone, &'static str)> {
        match self {
            Self::Trigger(trigger) => {
                let last = trigger.last.as_ref()?;
                Some(firing_outcome(&last.outcome, &trigger.source))
            }
            Self::Job(job) => {
                let last = job.last.as_ref()?;
                Some(job_outcome(&last.outcome, &job.kind))
            }
        }
    }

    pub fn run(&self) -> Command {
        match self {
            Self::Trigger(trigger) => Command::FireTrigger { id: trigger.id },
            Self::Job(job) => Command::RunJob { id: job.id },
        }
    }

    /// Pause it, or have it go on.
    pub fn toggle(&self) -> Command {
        let (id, enabled) = (self.id(), !self.enabled());
        match self {
            Self::Trigger(_) => Command::SetTriggerEnabled { id, enabled },
            Self::Job(_) => Command::SetJobEnabled { id, enabled },
        }
    }

    pub fn remove(&self) -> Command {
        match self {
            Self::Trigger(trigger) => Command::RemoveTrigger { id: trigger.id },
            Self::Job(job) => Command::RemoveJob { id: job.id },
        }
    }
}
