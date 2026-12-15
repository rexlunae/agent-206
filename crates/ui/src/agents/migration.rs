//! Moving agent profiles, teams and conversations started before agents
//! over to agents (AGT-080 – AGT-083). The Agents page offers it only while
//! there is something to move or old files to remove; the dialog shows the
//! gateway's plan, and applying names the plan by its digest, so only what
//! the user reviewed is applied.
use crate::{State, error::ErrorNotice, fresh::unexpected};
use a206_core::{
    Command, ErrorReport, Reply,
    migration::{AgentSource, KeptBecause, MigrationNote, MigrationPlan, OldFileKind},
};
use fc_dioxus::prelude::*;

fn decode_plan(reply: Reply) -> Result<MigrationPlan, ErrorReport> {
    match reply {
        Reply::Migration(plan) => Ok(*plan),
        Reply::Error(report) => Err(report),
        _ => Err(unexpected("a migration plan")),
    }
}

const UNFINISHED: &str = "The migration did not finish. If the gateway refused, nothing changed. Open the review again: what was already moved is listed as done.";

/// The offer on the Agents page, when the gateway has something to move.
/// `moved` runs once a step was taken, so the page reads its agents again.
#[component]
pub(crate) fn MigrationOffer(moved: EventHandler<()>) -> Element {
    // Read again with every gateway event, and before each review: a plan
    // shown from an older read would name a digest the gateway refuses.
    let plan = crate::fresh::use_fresh(true, || Command::MigrationPlan, decode_plan);
    let mut reviewing = use_signal(|| false);
    let Some(shown) = plan.value.read().clone() else {
        return rsx! {};
    };
    if shown.is_empty() && shown.old_files.is_empty() {
        return rsx! {};
    }
    let (title, body) = if shown.is_empty() {
        (
            "Old profile and team files remain",
            "Their agents exist now. Review them and remove the files when you are ready.",
        )
    } else {
        (
            "Move profiles, teams and older conversations to agents",
            "Agent profiles, teams and conversations started before agents can become agents. Nothing changes until you review and apply it, and the old files stay until you remove them.",
        )
    };
    rsx! {
        Alert { title: rsx! { "{title}" },
            "{body}"
            Cluster {
                Button { variant: ButtonVariant::Secondary, size: ButtonSize::Sm, aria_haspopup: "dialog",
                    aria_label: "Review the migration", onclick: move |_| {
                        plan.reload();
                        reviewing.set(true);
                    }, "Review" }
            }
        }
        if reviewing() && !plan.reading() {
            MigrationDialog { plan: shown,
                onclose: move |_| {
                    reviewing.set(false);
                    plan.reload();
                },
                ondone: move |_| {
                    reviewing.set(false);
                    plan.reload();
                    moved.call(());
                } }
        }
    }
}

/// The plan as the user reviews it, with the one step it offers: apply it,
/// or remove the old files once applied.
#[component]
fn MigrationDialog(
    plan: MigrationPlan,
    onclose: EventHandler<()>,
    ondone: EventHandler<()>,
) -> Element {
    let state = use_context::<State>();
    let mut busy = use_signal(|| false);
    let mut failure = use_signal(|| None::<ErrorReport>);
    // The plan confirmed is the one the dialog opened on: one changed since
    // is refused as a conflict.
    let shown = use_hook(|| plan.clone());
    let applying = !shown.is_empty();
    let digest = shown.digest.clone();
    let go = move |_| {
        let command = if applying {
            Command::ApplyMigration {
                digest: digest.clone(),
            }
        } else {
            Command::ConfirmMigration {
                digest: digest.clone(),
            }
        };
        busy.set(true);
        failure.set(None);
        crate::send_from(
            state,
            command,
            busy,
            failure,
            Some(UNFINISHED),
            move |taken| {
                if taken {
                    ondone.call(());
                }
            },
        );
    };
    let submit = match (applying, busy()) {
        (true, true) => "Moving…",
        (true, false) => "Move to agents",
        (false, true) => "Removing…",
        (false, false) => "Remove old files",
    };
    rsx! { Dialog { open: true, onclose: move |_| if !busy() { onclose.call(()) }, size: DialogSize::Lg, scrollable: true,
        title: rsx! { if applying { "Move to agents" } else { "Remove old files" } },
        footer: rsx! {
            Button { variant: ButtonVariant::Ghost, availability: Availability::enabled_when(!busy()), onclick: move |_| onclose.call(()), "Cancel" }
            Button { variant: if applying { ButtonVariant::Primary } else { ButtonVariant::Danger }, availability: Availability::enabled_when(!busy()), aria_label: submit, onclick: go, "{submit}" }
        },
        Stack {
            if !shown.agents.is_empty() {
                Text { overline: true, "Agents to create" }
                List { divided: true,
                    for planned in shown.agents.iter().cloned() {
                        ListItem { key: "{planned.draft.id}",
                            headline: rsx! { "{planned.draft.name}" },
                            supporting: rsx! { "{source(&planned.source)}{everywhere(&planned.draft)}" },
                            trailing: rsx! { Badge { tone: BadgeTone::Accent, "{planned.draft.function.label()}" } },
                        }
                    }
                }
            }
            if !shown.staffing.is_empty() {
                Text { tone: TextTone::Muted,
                    {staffed(shown.staffing.len(), shown.conversations.len())} }
            }
            if !shown.notes.is_empty() {
                Text { overline: true, "Left as it is" }
                List {
                    for (n, note) in shown.notes.iter().enumerate() {
                        ListItem { key: "{n}", headline: rsx! { "{describe(note)}" } }
                    }
                }
            }
            if !shown.old_files.is_empty() {
                Text { overline: true, "Old files" }
                List {
                    for file in shown.old_files.iter().cloned() {
                        ListItem { key: "{file.id}",
                            headline: rsx! { "{file.id}" },
                            supporting: rsx! { if file.kind == OldFileKind::Profile { "Agent profile, now an agent" } else { "Team, now its coordinator's agent" } },
                        }
                    }
                }
                if !applying {
                    Text { tone: TextTone::Muted, "Only these files are removed, and only if they are unchanged since they were moved." }
                }
            }
            if let Some(report) = failure() {
                ErrorNotice { report, title: "The migration did not finish".to_string() }
                Text { tone: TextTone::Muted, {UNFINISHED} }
            }
        }
    } }
}

/// Where a planned agent comes from, in a line.
/// What a planned agent is granted on every project, as a sentence after
/// where it comes from; nothing when it is granted nothing there (D-14).
fn everywhere(draft: &a206_core::AgentDraft) -> String {
    if draft.everywhere.is_empty() {
        return String::new();
    }
    let labels: Vec<&str> = draft.everywhere.iter().map(|c| c.label()).collect();
    format!(". On every project: {}", labels.join(", "))
}

fn source(source: &AgentSource) -> String {
    match source {
        AgentSource::Profile {
            profile,
            coordinates,
            member_of,
        } => {
            let mut line = format!("From profile {profile}");
            if !coordinates.is_empty() {
                line.push_str(&format!("; manages team {}", coordinates.join(", ")));
            }
            if !member_of.is_empty() {
                line.push_str(&format!("; member of team {}", member_of.join(", ")));
            }
            line
        }
        AgentSource::Conversations { mode, projects } => match projects.len() {
            1 => format!("Carries the project's older {} conversations", mode.label()),
            n => format!(
                "Carries the older {} conversations of {n} projects, staffed on each",
                mode.label()
            ),
        },
    }
}

fn staffed(staffing: usize, conversations: usize) -> String {
    let records = if staffing == 1 {
        "1 agent is staffed".to_owned()
    } else {
        format!("{staffing} agents are staffed")
    };
    let attached = if conversations == 1 {
        "1 conversation is attached".to_owned()
    } else {
        format!("{conversations} conversations are attached")
    };
    format!(
        "{records} on their projects with exactly the access their conversations had, and {attached} to them."
    )
}

/// A note, for the user.
fn describe(note: &MigrationNote) -> String {
    match note {
        MigrationNote::NoProject { title, .. } => {
            format!("“{title}” stays without an agent: it is outside any project.")
        }
        MigrationNote::IdTaken { profile } => format!(
            "Profile {profile} is skipped: an agent has or had its ID, or it changed after it was moved."
        ),
        MigrationNote::Unreadable { file, reason } => {
            format!("{file} is skipped: it could not be read ({reason}).")
        }
        MigrationNote::NoMode { profile } => {
            format!("Profile {profile} names no mode, so its agent chats.")
        }
        MigrationNote::MissingMember { team, member } => {
            format!("Team {team} names {member}, which is not moved, so it is left out.")
        }
        MigrationNote::ProjectFull { conversations, .. } => format!(
            "{conversations} conversations stay without an agent: their project staffs the most agents it may."
        ),
        MigrationNote::Narrowed { agent, dropped } => {
            let dropped: Vec<String> = dropped.iter().map(|c| format!("{c:?}")).collect();
            format!(
                "{agent} is created without {}: its function does not allow it.",
                dropped.join(", ")
            )
        }
        MigrationNote::Invalid { agent, reason } => {
            format!("{agent} is skipped: it would not be a valid agent ({reason}).")
        }
        MigrationNote::NoRoom { agent } => {
            format!("{agent} is skipped: the gateway holds the most agents it may.")
        }
        MigrationNote::Kept { kind, id, why } => {
            let kind = match kind {
                OldFileKind::Profile => "Profile",
                OldFileKind::Team => "Team",
            };
            match why {
                KeptBecause::AgentMissing => format!(
                    "{kind} {id} is kept: the agent it became no longer exists, so it is the only copy."
                ),
                KeptBecause::WorkItems { count } => format!(
                    "{kind} {id} is kept: {count} work items not yet started are assigned to it."
                ),
                KeptBecause::Team { team } => {
                    format!("{kind} {id} is kept: team {team} stays and reads it.")
                }
            }
        }
        MigrationNote::TeamIncomplete { team, agent } => {
            format!("{agent} is skipped: another agent of team {team} is, and a team moves whole.")
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::agents::tests::{answers, staffed};
    use crate::route::tests::Live;
    use a206_core::{
        AgentDraft, Command, Function, Reply,
        migration::{AgentSource, MigrationNote, MigrationPlan, PlannedAgent},
    };
    use std::{cell::RefCell, rc::Rc};

    fn reviewed() -> MigrationPlan {
        MigrationPlan {
            digest: "d".repeat(64),
            agents: vec![PlannedAgent {
                draft: AgentDraft {
                    id: "lead".into(),
                    name: "Lead".into(),
                    role: "Leads.".into(),
                    personality: None,
                    function: Function::Manage,
                    instructions: String::new(),
                    model: None,
                    helper_models: vec![],
                    capabilities: None,
                    everywhere: Default::default(),
                    tool_permissions: Default::default(),
                    routes: vec![],
                    reviewers: vec![],
                    skills: vec![],
                    max_active: 1,
                    effort: None,
                    accepts_from: vec![],
                    avatar: None,
                    disabled: false,
                },
                source: AgentSource::Profile {
                    profile: "lead".into(),
                    coordinates: vec!["crew".into()],
                    member_of: vec![],
                },
            }],
            notes: vec![MigrationNote::NoMode {
                profile: "lead".into(),
            }],
            ..MigrationPlan::default()
        }
    }

    #[test]
    fn the_agents_page_offers_the_reviewed_migration_and_applies_it_by_its_digest() {
        let (snapshot, project) = staffed();
        let sent = Rc::new(RefCell::new(Vec::new()));
        let seen = sent.clone();
        let others = answers(project);
        let mut app = Live::app_answering("/agents", snapshot, move |command| match command {
            Command::MigrationPlan => Some(Reply::Migration(Box::new(reviewed()))),
            Command::ApplyMigration { .. } => {
                seen.borrow_mut().push(command.clone());
                Some(Reply::Migration(Box::default()))
            }
            other => others(other),
        });
        app.work();
        let html = app.html();
        assert!(
            html.contains("Move profiles, teams and older conversations to agents"),
            "{html}"
        );
        app.click_named("Review the migration");
        app.settle();
        let html = app.html();
        assert!(html.contains("Agents to create"), "{html}");
        assert!(
            html.contains("From profile lead; manages team crew"),
            "{html}"
        );
        assert!(html.contains("Manage"), "{html}");
        assert!(html.contains("names no mode, so its agent chats"), "{html}");
        app.click_named("Move to agents");
        app.work();
        assert_eq!(
            *sent.borrow(),
            [Command::ApplyMigration {
                digest: "d".repeat(64)
            }]
        );
    }

    #[test]
    fn nothing_is_offered_when_nothing_is_left_to_move() {
        let (snapshot, project) = staffed();
        let others = answers(project);
        let mut app = Live::app_answering("/agents", snapshot, move |command| match command {
            Command::MigrationPlan => Some(Reply::Migration(Box::default())),
            other => others(other),
        });
        app.work();
        let html = app.html();
        assert!(!html.contains("Review the migration"), "{html}");
    }

    #[test]
    fn each_review_reads_the_plan_again_and_applies_the_digest_it_shows() {
        let (snapshot, project) = staffed();
        let sent = Rc::new(RefCell::new(Vec::new()));
        let seen = sent.clone();
        let reads = Rc::new(std::cell::Cell::new(0u32));
        let others = answers(project);
        let mut app = Live::app_answering("/agents", snapshot, move |command| match command {
            Command::MigrationPlan => {
                // A profile was edited after the page first read the plan.
                reads.set(reads.get() + 1);
                let mut plan = reviewed();
                plan.digest = reads.get().to_string().repeat(64);
                Some(Reply::Migration(Box::new(plan)))
            }
            Command::ApplyMigration { .. } => {
                seen.borrow_mut().push(command.clone());
                Some(Reply::Migration(Box::default()))
            }
            other => others(other),
        });
        app.work();
        app.click_named("Review the migration");
        app.work();
        app.settle();
        app.click_named("Move to agents");
        app.work();
        let sent = sent.borrow();
        let [Command::ApplyMigration { digest }] = sent.as_slice() else {
            panic!("{sent:?}");
        };
        assert_ne!(*digest, "1".repeat(64), "the page's first read was applied");
    }
}
