//! Work items: tasks for an agent profile or a team, in columns by status,
//! and the form that adds and edits one.
use super::Work;
use super::lanes::{self, Dragged, Lane};
use crate::forms::{self, Form, Question, Saving};
use crate::gateway::{self, Fresh, Line};
use crate::pages::Shell;
use crate::places::Place;
use crate::ui::{self, Colors, Tone};
use a206_core::{
    AgentProfiles, AgentTeams, Capability, Command, ErrorReport, Project, Reply, RunState,
    Snapshot, WorkAssignee, WorkItem, WorkItemDraft, WorkPriority, WorkStatus,
};
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::WindowExt;
use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ClickEvent, Context, Div, Entity, FontWeight, SharedString, Window, div, px,
};
use std::collections::BTreeSet;
use std::rc::Rc;

/// Whom work items go to.
pub(super) type Crew = (AgentProfiles, AgentTeams);

pub(super) async fn crew(line: Line) -> Result<Crew, ErrorReport> {
    let Reply::AgentProfiles(profiles) = line.ask(Command::AgentProfiles).await? else {
        return Err(gateway::unexpected("agent profiles"));
    };
    let Reply::AgentTeams(teams) = line.ask(Command::AgentTeams).await? else {
        return Err(gateway::unexpected("agent teams"));
    };
    Ok((profiles, teams))
}

fn tone(status: WorkStatus) -> Tone {
    match status {
        WorkStatus::Backlog | WorkStatus::Cancelled => Tone::Neutral,
        WorkStatus::Todo => Tone::Info,
        WorkStatus::InProgress => Tone::Accent,
        WorkStatus::Blocked => Tone::Danger,
        WorkStatus::Done => Tone::Success,
    }
}

/// Who an item goes to, by name while the profile or team is there.
fn assignee(assignee: Option<&WorkAssignee>, crew: Option<&Crew>) -> String {
    let (id, name) = match assignee {
        None => return "Unassigned".to_owned(),
        Some(WorkAssignee::Profile(id)) => (
            id,
            crew.map(|(profiles, _)| profiles.get(id).map(|p| p.name.clone())),
        ),
        Some(WorkAssignee::Team(id)) => (
            id,
            crew.map(|(_, teams)| teams.get(id).map(|t| t.name.clone())),
        ),
    };
    match name {
        Some(Some(name)) => name,
        Some(None) => format!("{id} (removed)"),
        // Not read yet.
        None => id.clone(),
    }
}

/// `item` as it is, to save with one thing changed.
fn draft(item: &WorkItem) -> WorkItemDraft {
    WorkItemDraft {
        id: Some(item.id),
        project: item.project,
        parent: item.parent,
        goal: item.goal,
        title: item.title.clone(),
        description: item.description.clone(),
        status: item.status,
        priority: item.priority,
        assignee: item.assignee.clone(),
        requested_capabilities: item.requested_capabilities.clone(),
        blocked_reason: item.blocked_reason.clone(),
    }
}

/// `item` moved to `status`; only a blocked one has a blocker.
fn moved(item: &WorkItem, status: WorkStatus, blocker: Option<String>) -> Command {
    Command::SaveWorkItem {
        draft: WorkItemDraft {
            status,
            blocked_reason: blocker,
            ..draft(item)
        },
        expected_revision: Some(item.revision),
    }
}

/// Whether `item` can be started: assigned, open and not sent out before.
fn startable(item: &WorkItem) -> bool {
    item.assignee.is_some()
        && !item.brief_admitted
        && !matches!(item.status, WorkStatus::Done | WorkStatus::Cancelled)
}

impl Work {
    pub(super) fn goals_and_items(
        &self,
        snapshot: &Snapshot,
        project: &Project,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let goals = self.goal_cards(snapshot, project.id, cx);
        let lanes = WorkStatus::ALL
            .into_iter()
            .map(|status| {
                let items = snapshot
                    .work_items
                    .iter()
                    .filter(|item| item.project == project.id && item.status == status);
                let this = cx.entity().downgrade();
                Lane {
                    title: status.label().into(),
                    tone: tone(status),
                    cards: items.map(|item| self.item(item, snapshot, cx)).collect(),
                    takes: Rc::new(move |item: &WorkItem| item.status != status),
                    drop: Rc::new(move |item, window, cx| {
                        this.update(cx, |this, cx| this.move_item(item, status, window, cx))
                            .ok();
                    }),
                }
            })
            .collect();
        let heading = |words: &'static str| {
            div()
                .px_5()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .child(words)
        };
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(heading("Goals"))
            .child(
                div()
                    .id("goals")
                    .flex_none()
                    .max_h(px(260.))
                    .overflow_y_scroll()
                    .px_5()
                    .pb_2()
                    .child(goals),
            )
            .child(heading("Work items"))
            .child(lanes::board("work-items", lanes, cx))
            .into_any_element()
    }

    fn item(&self, item: &WorkItem, snapshot: &Snapshot, cx: &mut Context<Self>) -> AnyElement {
        let c = Colors::of(cx);
        let id = item.id;
        let starting = self.starting.contains(&id);
        let goal = item
            .goal
            .and_then(|goal| snapshot.goals.iter().find(|g| g.id == goal))
            .map(|goal| goal.title.clone());
        let run = if starting {
            Some(("Starting", Tone::Info))
        } else {
            match item.run_state {
                Some(RunState::Running | RunState::Cancelling) => Some(("Running", Tone::Info)),
                Some(RunState::Failed) => Some(("Failed", Tone::Danger)),
                Some(RunState::Cancelled) => Some(("Stopped", Tone::Neutral)),
                Some(RunState::Idle | RunState::Complete) | None => None,
            }
        };
        let waits = item.status == WorkStatus::Blocked;
        let blocker = item.blocked_reason.clone().filter(|_| waits);
        let failure = item
            .run_error
            .as_ref()
            .filter(|_| item.run_state == Some(RunState::Failed))
            .map(|report| format!("{report:#}"));
        let card = div()
            .flex()
            .flex_col()
            .gap_1p5()
            .p_2p5()
            .rounded_md()
            .border_1()
            .border_color(c.card_border)
            .bg(c.surface)
            .text_color(c.text)
            .text_sm()
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .line_clamp(3)
                    .child(item.title.clone()),
            )
            .children(goal.map(|goal| ui::small(goal, cx).truncate()))
            .children([blocker, failure].into_iter().flatten().map(|words| {
                div()
                    .text_xs()
                    .text_color(c.danger_text)
                    .line_clamp(3)
                    .child(words)
            }))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1p5()
                    .child(
                        ui::small(
                            assignee(item.assignee.as_ref(), self.crew.value.as_ref()),
                            cx,
                        )
                        .flex_1(),
                    )
                    .when(item.priority != WorkPriority::Normal, |row| {
                        let tone = match item.priority {
                            WorkPriority::Low | WorkPriority::Normal => Tone::Neutral,
                            WorkPriority::High => Tone::Warning,
                            WorkPriority::Urgent => Tone::Danger,
                        };
                        row.child(ui::chip(item.priority.label(), tone, cx))
                    })
                    .children(run.map(|(words, tone)| ui::chip(words, tone, cx))),
            );
        let this = cx.entity().downgrade();
        let ready = self.shell.gateway.read(cx).ready();
        let started = item.clone();
        let card = card.when(startable(item) && !starting, |card| {
            // The card opens on a click of its own.
            let start = cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.start(&started, window, cx);
            });
            let button = ui::button(id, "Start", ButtonVariant::Secondary, ready, start);
            card.child(div().flex().child(button))
        });
        let opened = item.clone();
        lanes::draggable(
            SharedString::from(format!("item-{id}")),
            format!("item:{}", item.title),
            card,
            Dragged {
                value: item.clone(),
                title: item.title.clone().into(),
            },
            move |window, cx| {
                let item = opened.clone();
                this.update(cx, |this, cx| this.open_item(Some(item), window, cx))
                    .ok();
            },
            cx,
        )
    }

    fn move_item(
        &mut self,
        item: &WorkItem,
        to: WorkStatus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if to != WorkStatus::Blocked {
            let what = format!("“{}” did not move to {}", item.title, to.label());
            self.change(what, moved(item, to, None), window, cx);
            return;
        }
        let question = Question {
            title: format!("Block “{}”", item.title).into(),
            label: "What blocks it",
            hint: None,
            verb: "Block",
            doing: "Blocking the work item",
            written: item.blocked_reason.clone().unwrap_or_default(),
        };
        let item = item.clone();
        forms::ask(question, &self.shell.gateway, window, cx, move |reason| {
            moved(&item, to, Some(reason))
        });
    }

    /// Send `item`'s brief to its assignee. The answer comes once the run
    /// ends, so a failure may show much later.
    fn start(&mut self, item: &WorkItem, window: &Window, cx: &mut Context<Self>) {
        if !self.starting.insert(item.id) {
            return;
        }
        self.failure = None;
        let (id, title) = (item.id, item.title.clone());
        let gateway = self.shell.gateway.clone();
        gateway::change(
            &gateway,
            "Starting the work item",
            Command::StartWorkItem { item: id },
            window,
            cx,
            move |this, result, _, _| {
                this.starting.remove(&id);
                if let Err(report) = result {
                    this.failure = Some((format!("“{title}” did not start").into(), report));
                }
            },
        );
        cx.notify();
    }

    /// Open the form on `item`, or on a new one.
    pub(super) fn open_item(
        &mut self,
        item: Option<WorkItem>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let snapshot = self.shell.gateway.read(cx).snapshot.clone();
        let chosen = item.as_ref().map(|item| item.project).or(self.project);
        let project = snapshot
            .projects
            .iter()
            .find(|project| Some(project.id) == chosen)
            .or_else(|| snapshot.projects.first());
        let Some(project) = project else { return };
        let granted = snapshot
            .thread(project.manager)
            .map(|manager| manager.grant.capabilities.clone())
            .unwrap_or_default();
        // What the page knows until the form has read them itself.
        let mut crew = Fresh::default();
        crew.value.clone_from(&self.crew.value);
        let draft = item.as_ref().map_or_else(
            || WorkItemDraft {
                id: None,
                project: project.id,
                parent: None,
                goal: None,
                title: String::new(),
                description: String::new(),
                status: WorkStatus::Todo,
                priority: WorkPriority::Normal,
                assignee: None,
                requested_capabilities: BTreeSet::new(),
                blocked_reason: None,
            },
            draft,
        );
        let heading = if item.is_some() {
            "Work item"
        } else {
            "New work item"
        };
        let form = cx.new(|cx| ItemForm {
            shell: self.shell.clone(),
            title: forms::line(draft.title.clone(), "", window, cx),
            description: forms::text(draft.description.clone(), 4, window, cx),
            blocker: forms::line(
                draft.blocked_reason.clone().unwrap_or_default(),
                "",
                window,
                cx,
            ),
            item,
            draft,
            crew,
            granted,
            saving: Saving::default(),
        });
        let field = form.read(cx).title.clone();
        forms::open(heading, 600., form, window, cx);
        field.update(cx, |field, cx| field.focus(window, cx));
    }
}

struct ItemForm {
    shell: Shell,
    /// The item edited, as it was when this opened.
    item: Option<WorkItem>,
    /// The choices made so far; the words are in the fields.
    draft: WorkItemDraft,
    title: Entity<InputState>,
    description: Entity<TextareaState>,
    blocker: Entity<InputState>,
    /// Whom it can be given to. The journal does not tell when these change,
    /// so the form reads them as it opens.
    crew: Fresh<Crew>,
    /// What the project's coordinator holds, and so can pass on.
    granted: BTreeSet<Capability>,
    saving: Saving,
}

impl ItemForm {
    fn blocked(&self) -> bool {
        self.draft.status == WorkStatus::Blocked
    }

    fn ready(&self, cx: &App) -> bool {
        !forms::written(&self.title, cx).is_empty()
            && (!self.blocked() || !forms::written(&self.blocker, cx).is_empty())
    }

    /// A choice that changes the draft when picked.
    fn choice<T: Clone + PartialEq + 'static>(
        what: &'static str,
        current: &T,
        options: Vec<(T, SharedString)>,
        set: fn(&mut WorkItemDraft, T),
        cx: &mut Context<Self>,
    ) -> (&'static str, AnyElement) {
        let this = cx.entity().downgrade();
        let choice = ui::choice(what, current, options, move |picked, _, cx| {
            this.update(cx, |form, cx| {
                set(&mut form.draft, picked);
                cx.notify();
            })
            .ok();
        });
        (what, choice)
    }

    fn assignees(&self) -> Vec<(Option<WorkAssignee>, SharedString)> {
        let mut options = vec![(None, SharedString::from("Unassigned"))];
        if let Some((profiles, teams)) = &self.crew.value {
            for profile in &profiles.profiles {
                let to = WorkAssignee::Profile(profile.id.clone());
                options.push((Some(to), profile.name.clone().into()));
            }
            for team in &teams.teams {
                let to = WorkAssignee::Team(team.id.clone());
                options.push((Some(to), format!("{} (team)", team.name).into()));
            }
        }
        let current = &self.draft.assignee;
        if !options.iter().any(|(option, _)| option == current) {
            let name = assignee(current.as_ref(), self.crew.value.as_ref());
            options.push((current.clone(), name.into()));
        }
        options
    }

    /// What became of the item's run, and the way to its conversation.
    fn run(&self, cx: &mut Context<Self>) -> Option<Div> {
        let item = self.item.as_ref()?;
        let failure: Option<&ErrorReport> = item
            .run_error
            .as_ref()
            .filter(|_| item.run_state == Some(RunState::Failed));
        let thread = item.thread;
        if failure.is_none() && thread.is_none() {
            return None;
        }
        let conversation = thread.map(|thread| {
            let shell = self.shell.clone();
            let open = move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                window.close_all_dialogs(cx);
                shell.go(Place::Chat(Some(thread)), window, cx);
            };
            let variant = ButtonVariant::Secondary;
            div().flex().child(ui::button(
                item.id,
                "Open conversation",
                variant,
                true,
                open,
            ))
        });
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .children(failure.map(|report| ui::problem("Its run failed", report, cx)))
                .children(conversation),
        )
    }
}

impl Form for ItemForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ready(cx) {
            return;
        }
        let mut draft = self.draft.clone();
        draft.title = forms::written(&self.title, cx);
        draft.description = forms::whole_text(&self.description, cx);
        draft.blocked_reason = self.blocked().then(|| forms::written(&self.blocker, cx));
        if draft.assignee.is_none() {
            // Capabilities go with whom the item is given to.
            draft.requested_capabilities.clear();
        }
        let command = Command::SaveWorkItem {
            draft,
            expected_revision: self.item.as_ref().map(|item| item.revision),
        };
        let gateway = self.shell.gateway.clone();
        forms::save(
            self,
            &gateway,
            "Saving the work item",
            command,
            window,
            cx,
            |_, _, _| {},
        );
    }
}

impl Render for ItemForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let gateway = self.shell.gateway.clone();
        gateway::keep_fresh_by(
            self,
            &gateway,
            |form| &mut form.crew,
            |_, line| crew(line),
            cx,
        );
        let snapshot = self.shell.gateway.read(cx).snapshot.clone();
        let own = self.draft.id;
        let none = || SharedString::from("None");
        let mut goals = vec![(None, none())];
        for goal in &snapshot.goals {
            if goal.project == self.draft.project {
                goals.push((Some(goal.id), goal.title.clone().into()));
            }
        }
        let mut parents = vec![(None, none())];
        for item in &snapshot.work_items {
            if item.project == self.draft.project && Some(item.id) != own {
                parents.push((Some(item.id), item.title.clone().into()));
            }
        }
        let draft = self.draft.clone();
        let mut choices = vec![
            Self::choice(
                "Assigned to",
                &draft.assignee,
                self.assignees(),
                |draft, to| draft.assignee = to,
                cx,
            ),
            Self::choice(
                "Status",
                &draft.status,
                WorkStatus::ALL.map(|s| (s, s.label().into())).to_vec(),
                |draft, status| draft.status = status,
                cx,
            ),
            Self::choice(
                "Priority",
                &draft.priority,
                WorkPriority::ALL.map(|p| (p, p.label().into())).to_vec(),
                |draft, priority| draft.priority = priority,
                cx,
            ),
        ];
        if goals.len() > 1 {
            let set = |draft: &mut WorkItemDraft, goal| draft.goal = goal;
            choices.push(Self::choice("Goal", &draft.goal, goals, set, cx));
        }
        if parents.len() > 1 {
            let set = |draft: &mut WorkItemDraft, parent| draft.parent = parent;
            choices.push(Self::choice("Part of", &draft.parent, parents, set, cx));
        }
        let asks = !(self.granted.is_empty() && draft.requested_capabilities.is_empty());
        if draft.assignee.is_some() && asks {
            let this = cx.entity().downgrade();
            // One it asks for already can be taken off whatever is granted now.
            let options = self
                .granted
                .union(&draft.requested_capabilities)
                .map(|capability| (*capability, capability.label().into()))
                .collect();
            choices.push((
                "Allowed to",
                ui::several(
                    "Allowed to",
                    "Nothing more",
                    &draft.requested_capabilities,
                    options,
                    move |capabilities, _, cx| {
                        this.update(cx, |form, cx| {
                            form.draft.requested_capabilities = capabilities;
                            cx.notify();
                        })
                        .ok();
                    },
                ),
            ));
        }
        let ready = self.ready(cx);
        let blocker = self
            .blocked()
            .then(|| forms::line_field("What blocks it", None, &self.blocker, cx));
        let run = self.run(cx);
        let verb = if own.is_some() {
            "Save"
        } else {
            "Add work item"
        };
        let unread = self.crew.failure.as_ref();
        let unread = unread.map(|report| ui::problem("Agent profiles were not read", report, cx));
        forms::fields()
            .children(run)
            .children(unread)
            .child(forms::line_field("Title", None, &self.title, cx))
            .child(forms::text_field(
                "Description",
                None,
                &self.description,
                cx,
            ))
            .child(forms::beside(choices, cx))
            .children(blocker)
            .child(forms::footer(self, verb, ready, cx))
    }
}
