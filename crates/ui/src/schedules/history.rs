//! A job's run history, loaded from the gateway on demand.
use super::job::RunFailures;
use crate::{call, error::ErrorNotice, tone::badge_tone};
use a206_core::{
    Command, ErrorKind, ErrorReport, Job, JobKind, JobRun, Reply,
    schedule::{MAX_JOB_RUNS, format_interval},
    scheduled::{delivery, job_outcome, show_time},
};
use fc_dioxus::prelude::*;
use jiff::tz::TimeZone;
use uuid::Uuid;

async fn load_runs(id: Uuid) -> Result<Vec<JobRun>, ErrorReport> {
    match call(Command::JobRuns { id }).await? {
        Reply::JobRuns(runs) => Ok(runs),
        Reply::Error(report) => Err(report),
        _ => Err(ErrorReport::new(
            ErrorKind::Protocol,
            "gateway did not list the job's runs",
        )),
    }
}

/// A job's latest runs, newest first, as the gateway keeps them.
#[component]
pub(super) fn JobHistory(job: Job) -> Element {
    let id = job.id;
    let mut runs = use_signal(|| None::<Vec<JobRun>>);
    let mut failure = use_signal(|| None::<ErrorReport>);
    // Only the newest request's reply is shown, so a slow earlier one never
    // replaces it.
    let mut latest = use_signal(|| 0_u64);
    let mut reload = move || {
        let request = latest() + 1;
        latest.set(request);
        spawn(async move {
            let loaded = load_runs(id).await;
            if latest() != request {
                return;
            }
            match loaded {
                Ok(list) => {
                    failure.set(None);
                    runs.set(Some(list));
                }
                Err(report) => failure.set(Some(report)),
            }
        });
    };
    // Each change to the latest run (a new run, or how one ended) is in the
    // history too, as is an earlier run ending after a newer one started.
    let (last, settled) = (job.last.clone(), job.history);
    use_effect(use_reactive!(|last, settled| {
        let _ = (last, settled);
        reload();
    }));
    rsx! { Stack {
        if let Some(report) = failure() { ErrorNotice { report, title: "Run history unavailable".to_string(), dismiss: move |_| failure.set(None) } }
        match runs() {
            None if failure().is_none() => rsx! { Text { tone: TextTone::Muted, "Loading run history…" } },
            None => rsx! {},
            Some(list) => rsx! { RunList { runs: list, kind: job.kind.clone() } },
        }
        div { Button { size: ButtonSize::Sm, variant: ButtonVariant::Ghost, onclick: move |_| reload(), "Refresh run history" } }
    } }
}

#[component]
pub(super) fn RunList(runs: Vec<JobRun>, kind: JobKind) -> Element {
    let zone = TimeZone::system();
    if runs.is_empty() {
        return rsx! { Text { tone: TextTone::Muted, "It has not run yet." } };
    }
    rsx! {
        Text { tone: TextTone::Muted, "The gateway keeps the latest {MAX_JOB_RUNS} runs of each scheduled message, newest first." }
        Stack { tag: HtmlTag::Ul,
            for run in runs {
                li { key: "{run.id}",
                    { let (tone, label) = job_outcome(&run.outcome, &kind); rsx! {
                        Cluster {
                            span { "{show_time(run.at, &zone)}" }
                            Badge { tone: badge_tone(tone), "{label}" }
                            if let Some(ended) = run.ended { Text { tag: HtmlTag::Span, tone: TextTone::Muted, "took {format_interval(ended.saturating_sub(run.at))}" } }
                            if let Some(posted) = &run.delivery { { let (tone, label) = delivery(posted); rsx! { Badge { tone: badge_tone(tone), "{label}" } } } }
                        }
                    } }
                    RunFailures { outcome: run.outcome.clone(), delivery: run.delivery.clone(), refused: "Not sent", failed: "Reply not posted" }
                }
            }
        }
    }
}
