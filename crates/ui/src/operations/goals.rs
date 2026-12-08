//! A project's goals: each with its status, and a dialog that adds one.
use super::{parse_named, save};
use crate::{State, error::ErrorNotice};
use a206_core::{Command, ErrorReport, Goal, GoalDraft, GoalStatus, Reply};
use fc_dioxus::prelude::*;
use uuid::Uuid;

/// The goals of `project`, with a button that adds one in a dialog.
#[component]
pub(super) fn Goals(project: Uuid, goals: Vec<Goal>) -> Element {
    let mut adding = use_signal(|| false);
    rsx! { Card {
        CardHeader {
            CardHeading {
                CardTitle { "Goals" }
                CardSubtitle { "Record project outcomes explicitly. Goal status is changed by a person, not inferred from task completion." }
            }
            Button { size: ButtonSize::Sm, variant: ButtonVariant::Secondary, aria_haspopup: "dialog", onclick: move |_| adding.set(true),
                Icon { name: IconName::Plus, size: IconSize::Sm } "Add goal" }
        }
        CardBody {
            if goals.is_empty() {
                Text { tone: TextTone::Muted, "No goals for this project yet." }
            }
            for goal in &goals {
                GoalCard { key: "{goal.id}:{goal.revision}", goal: goal.clone(), goals: goals.clone() }
            }
        }
        if adding() { NewGoal { project, goals, onclose: move |_| adding.set(false) } }
    } }
}

/// The form that adds a goal, in a dialog. It closes once the gateway saved
/// the goal; a refusal stays inside it with what was typed.
#[component]
fn NewGoal(project: Uuid, goals: Vec<Goal>, onclose: EventHandler<()>) -> Element {
    let state = use_context::<State>();
    let mut title = use_signal(String::new);
    let mut outcome = use_signal(String::new);
    let mut parent = use_signal(String::new);
    let mut saving = use_signal(|| false);
    let mut failure = use_signal(|| None::<ErrorReport>);
    let ready = !saving() && !title().trim().is_empty() && !outcome().trim().is_empty();
    rsx! { Dialog { open: true, onclose: move |_| if !saving() { onclose.call(()) }, title: rsx! { "Add a goal" }, size: DialogSize::Md, scrollable: true,
        footer: rsx! {
            Button { variant: ButtonVariant::Ghost, availability: Availability::enabled_when(!saving()), onclick: move |_| onclose.call(()), "Cancel" }
            Button {
                variant: ButtonVariant::Primary,
                availability: Availability::enabled_when(ready),
                onclick: move |_| {
                    let draft = GoalDraft {
                        id: None,
                        project,
                        parent: Uuid::parse_str(&parent()).ok(),
                        title: title().trim().to_owned(),
                        outcome: outcome().trim().to_owned(),
                        status: GoalStatus::Active,
                    };
                    saving.set(true);
                    failure.set(None);
                    spawn(async move {
                        let saved = save(
                            Command::SaveGoal { draft, expected_revision: None },
                            |reply| matches!(reply, Reply::Goal(_)),
                            "gateway did not save the goal",
                        )
                        .await;
                        crate::refresh(state).await;
                        match saved {
                            Ok(()) => onclose.call(()),
                            Err(report) => {
                                failure.set(Some(report));
                                saving.set(false);
                            }
                        }
                    });
                },
                if saving() { "Saving…" } else { "Add goal" }
            }
        },
        Stack {
            if let Some(report) = failure() { ErrorNotice { report, title: "Goal not saved".to_string() } }
            Field {
                label: rsx! { "Goal title" },
                Input { value: ReadSignal::from(title), oninput: move |value| title.set(value), placeholder: "A measurable outcome" }
            }
            Field {
                label: rsx! { "Outcome" },
                Textarea { value: ReadSignal::from(outcome), oninput: move |value| outcome.set(value), rows: "3", placeholder: "Describe how the team will know this goal is achieved" }
            }
            Field {
                label: rsx! { "Parent goal" }, hint: rsx! { "Optional." },
                NativeSelect {
                    value: parent(),
                    onchange: move |value| parent.set(value),
                    option { value: "", "No parent" }
                    for goal in &goals {
                        option { value: "{goal.id}", "{goal.title}" }
                    }
                }
            }
        }
    } }
}

/// One goal, with the parent it is part of and a status a person sets.
#[component]
fn GoalCard(goal: Goal, goals: Vec<Goal>) -> Element {
    let state = use_context::<State>();
    let mut status = use_signal(|| format!("{:?}", goal.status));
    let mut failure = use_signal(|| None::<ErrorReport>);
    let parent = goal
        .parent
        .and_then(|parent| goals.iter().find(|candidate| candidate.id == parent));
    rsx! {
        Card { variant: CardVariant::Subtle,
            CardBody {
                Cluster { justify: ClusterJustify::Between,
                    Stack {
                        strong { "{goal.title}" }
                        if let Some(parent) = parent { Text { tone: TextTone::Muted, "Part of {parent.title}" } }
                        p { "{goal.outcome}" }
                    }
                    Cluster {
                        NativeSelect {
                            value: status(),
                            onchange: move |value| status.set(value),
                            for candidate in GoalStatus::ALL {
                                option { value: "{candidate:?}", "{candidate.label()}" }
                            }
                        }
                        Button {
                            variant: ButtonVariant::Secondary,
                            onclick: move |_| {
                                let Some(status) = parse_named(GoalStatus::ALL, &status()) else { return; };
                                let draft = GoalDraft {
                                    id: Some(goal.id),
                                    project: goal.project,
                                    parent: goal.parent,
                                    title: goal.title.clone(),
                                    outcome: goal.outcome.clone(),
                                    status,
                                };
                                let expected_revision = Some(goal.revision);
                                spawn(async move {
                                    let saved = save(
                                        Command::SaveGoal { draft, expected_revision },
                                        |reply| matches!(reply, Reply::Goal(_)),
                                        "gateway did not update the goal",
                                    )
                                    .await;
                                    failure.set(saved.err());
                                    crate::refresh(state).await;
                                });
                            },
                            "Save status"
                        }
                    }
                }
                if let Some(report) = failure() { ErrorNotice { report, title: "Goal status was not saved".to_string() } }
            }
        }
    }
}
