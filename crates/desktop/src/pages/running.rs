//! Running: every reply in progress with the helpers it started, and the
//! scheduled messages being answered.
use super::Pages;
use crate::chat::conversation::without_messages;
use crate::gateways::{self, Showing};
use crate::places::Place;
use crate::ui::{self, Colors, Pressable as _, Shades as _, Tone};
use a206_core::words::{asks, pausable, resumable};
use a206_core::{Command, Id, JobOutcome, PlanStatus, PlanStep, RunState, Snapshot, Thread};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, EmptyState, Icon, IconSize};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, ClickEvent, Context, FontWeight, SharedString, div, px};
use std::collections::BTreeSet;

/// A conversation in progress at its depth under the one that started it.
pub struct Run {
    pub thread: Thread,
    pub depth: usize,
}

/// What runs now: each conversation that no other running one started,
/// followed by its running helpers, depth first.
pub fn trees(snapshot: &Snapshot) -> Vec<Vec<Run>> {
    let live: Vec<&Thread> = snapshot
        .threads
        .iter()
        .filter(|thread| thread.state.is_active())
        .collect();
    let started_by = |thread: &Thread| {
        thread
            .parent
            .filter(|parent| live.iter().any(|other| other.id == *parent))
    };
    let mut seen = BTreeSet::new();
    let mut trees = vec![];
    // Parents that start each other in a ring have no root; the second pass
    // shows them all the same.
    for rooted in [true, false] {
        for thread in &live {
            if seen.contains(&thread.id) || (rooted && started_by(thread).is_some()) {
                continue;
            }
            let mut tree = vec![];
            let mut next = vec![(*thread, 0)];
            while let Some((thread, depth)) = next.pop() {
                if !seen.insert(thread.id) {
                    continue;
                }
                tree.push(Run {
                    thread: without_messages(thread),
                    depth,
                });
                let helpers = live
                    .iter()
                    .rev()
                    .filter(|other| other.parent == Some(thread.id));
                next.extend(helpers.map(|helper| (*helper, depth + 1)));
            }
            trees.push(tree);
        }
    }
    trees
}

/// What a running conversation is doing, in a few words.
pub fn status(thread: &Thread) -> (String, Tone) {
    if a206_core::waiting::count(thread) > 0 {
        return (format!("Waiting for {}", asks(thread)), Tone::Warning);
    }
    if thread.state == RunState::Cancelling {
        return ("Stopping".to_owned(), Tone::Warning);
    }
    if thread.paused {
        let words = if thread.held { "Paused" } else { "Pausing" };
        return (words.to_owned(), Tone::Neutral);
    }
    if thread.compacting.is_some() {
        return ("Compacting".to_owned(), Tone::Info);
    }
    if thread.held {
        return ("Held by a paused run".to_owned(), Tone::Neutral);
    }
    ("Running".to_owned(), Tone::Info)
}

/// What it works on right now, as far as anyone said: a helper's latest
/// report, the step of its plan in progress, or the backend's own words.
fn doing(thread: &Thread) -> Option<String> {
    let reported = thread.report.as_ref().map(|report| match report.progress {
        Some(progress) => format!("{} · {progress}%", report.status),
        None => report.status.clone(),
    });
    let step = || {
        let active = |step: &&PlanStep| step.status == PlanStatus::InProgress;
        thread.plan.iter().find(active).map(|s| s.text.clone())
    };
    reported
        .or_else(step)
        .or_else(|| thread.backend_activity.clone())
}

pub fn render(pages: &Pages, cx: &mut Context<Pages>) -> impl IntoElement + use<> {
    let gateway = pages.shell.gateway.read(cx);
    let snapshot = gateway.snapshot.clone();
    let ready = gateway.ready();
    let trees = trees(&snapshot);
    let answering: Vec<(Id, String, Id, Option<String>)> = snapshot
        .jobs
        .iter()
        .filter(|job| {
            job.last
                .as_ref()
                .is_some_and(|run| run.outcome == JobOutcome::Running)
        })
        .map(|job| {
            let title = snapshot.thread(job.thread).map(|t| t.title.clone());
            (job.id, job.name.clone(), job.thread, title)
        })
        .collect();
    let mut body = div().flex().flex_col().gap_4();
    if trees.is_empty() && answering.is_empty() {
        body =
            body.child(EmptyState::new("running-empty", "Nothing is running").icon(IconName::Play));
    }
    for tree in trees {
        body = body.child(tree_card(tree, ready, cx));
    }
    if !answering.is_empty() {
        let mut rows = div().flex().flex_col();
        for (id, name, thread, title) in answering {
            let known = title.is_some();
            let within = title.unwrap_or_else(|| "a conversation that is gone".to_owned());
            rows = rows.child(
                ui::row(format!("running-job-{id}"), cx)
                    .child(icon(format!("running-job-icon-{id}"), IconName::Calendar))
                    .child(ui::clipped(format!("{name} in {within}")))
                    .when(known, |row| {
                        row.pressable(cx).on_click(cx.listener(
                            move |pages, _: &ClickEvent, window, cx| {
                                pages.shell.go(Place::Chat(Some(thread)), window, cx);
                            },
                        ))
                    }),
            );
        }
        body = body.child(ui::card("Scheduled messages", rows, cx));
    }
    let body = body.children(gateways::cards(&pages.shell, Showing::Running, cx));
    ui::page("running-page", IconName::Play, "Running", div(), body, cx)
}

fn icon(id: String, name: IconName) -> Icon {
    Icon::new(SharedString::from(id), name)
        .size(IconSize::Sm)
        .decorative()
}

/// One conversation in progress and its helpers.
fn tree_card(tree: Vec<Run>, ready: bool, cx: &mut Context<Pages>) -> AnyElement {
    let c = Colors::of(cx);
    let mut card = div()
        .flex()
        .flex_col()
        .p_2()
        .rounded_lg()
        .border_1()
        .border_color(c.card_border)
        .bg(c.card);
    for run in tree {
        card = card.child(run_row(run, ready, cx));
    }
    card.into_any_element()
}

/// Who does the work: the agent, or the mode and backend it runs with.
fn works_as(thread: &Thread) -> String {
    let named = thread.works_as.as_ref().or(thread.agent.as_ref());
    match named {
        Some(agent) => format!("{} · {}", agent.name, thread.backend.label()),
        None => format!("{} · {}", thread.mode.label(), thread.backend.label()),
    }
}

fn run_row(run: Run, ready: bool, cx: &mut Context<Pages>) -> impl IntoElement + use<> {
    let c = Colors::of(cx);
    let Run { thread, depth } = run;
    let id = thread.id;
    let (words, tone) = status(&thread);
    let done = thread
        .plan
        .iter()
        .filter(|step| step.status == PlanStatus::Done)
        .count();
    let indent = px(24. * f32::from(u8::try_from(depth.min(8)).unwrap_or(8)));
    ui::row(format!("run-{id}"), cx)
        .min_h(px(40.))
        .pressable(cx)
        .pl(px(8.) + indent)
        .child(
            icon(
                format!("run-icon-{id}"),
                if depth == 0 {
                    IconName::Send
                } else {
                    IconName::User
                },
            )
            .color(tone.text(&c)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .when(depth == 0, |title| title.font_weight(FontWeight::SEMIBOLD))
                                .child(thread.title.clone()),
                        )
                        .child(ui::small(works_as(&thread), cx).flex_none()),
                )
                .children(doing(&thread).map(|words| ui::small(words, cx).truncate())),
        )
        .when(!thread.plan.is_empty(), |row| {
            row.child(ui::chip(
                format!(
                    "Step {} of {}",
                    (done + 1).min(thread.plan.len()),
                    thread.plan.len()
                ),
                Tone::Accent,
                cx,
            ))
        })
        .when(!thread.steering.is_empty(), |row| {
            row.child(ui::chip(
                format!("{} queued", thread.steering.len()),
                Tone::Neutral,
                cx,
            ))
        })
        .child(ui::status_pill(words, tone, cx))
        .when(resumable(&thread), |row| {
            row.child(act(
                id,
                "Resume",
                ready,
                Command::ResumeRun { thread: id },
                cx,
            ))
        })
        .when(pausable(&thread), |row| {
            row.child(act(
                id,
                "Pause",
                ready,
                Command::PauseRun { thread: id },
                cx,
            ))
        })
        .when(thread.state != RunState::Cancelling, |row| {
            row.child(act(
                id,
                "Stop",
                ready,
                Command::CancelRun { thread: id },
                cx,
            ))
        })
        .on_click(cx.listener(move |pages, _: &ClickEvent, window, cx| {
            pages.shell.go(Place::Chat(Some(id)), window, cx);
        }))
}

/// A button that sends `command` about conversation `id`.
fn act(
    id: Id,
    label: &'static str,
    ready: bool,
    command: Command,
    cx: &mut Context<Pages>,
) -> AnyElement {
    ui::button(
        id,
        label,
        ButtonVariant::Secondary,
        ready,
        cx.listener(move |pages, _, _, cx| {
            // The row beneath opens the conversation.
            cx.stop_propagation();
            let doing = match label {
                "Pause" => "Pausing the run",
                "Resume" => "Resuming the run",
                _ => "Stopping the run",
            };
            pages.shell.send(doing, command.clone(), cx);
        }),
    )
}
