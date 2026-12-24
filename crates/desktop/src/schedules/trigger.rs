//! The form that adds or edits a trigger: for which agent on which project,
//! what sets it off, and what it does then.
use super::args::ArgFields;
use super::entry;
use super::when::When;
use crate::finder::{self, Finder, Named};
use crate::forms::{self, Form, Saving};
use crate::gateway::{self, Fresh};
use crate::pages::Shell;
use crate::tickets::{self, form::criteria};
use crate::ui;
use a206_core::messengers::post_destinations;
use a206_core::scheduled::form::{
    Answers, Does, Fires, Incomplete, agent_conversations, fire_choices, post_choices, staffed,
    still_offered, ticket_changes,
};
use a206_core::tickets::{Party, TicketKind, TicketPriority};
use a206_core::triggers::{Trigger, TriggerDraft};
use a206_core::{Agents, Command, Id, Schedule, ScheduleInputError, Snapshot};
use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Div, Entity, SharedString, Window, div, px};

/// Open the form on `trigger`, or for a new one.
pub fn open(shell: &Shell, trigger: Option<&Trigger>, window: &mut Window, cx: &mut App) {
    let title = trigger.map_or_else(
        || SharedString::from("New trigger"),
        |trigger| format!("Edit {}", trigger.name).into(),
    );
    let shell = shell.clone();
    let form = cx.new(|cx| TriggerForm::new(shell, trigger, window, cx));
    let name = form.read(cx).name.clone();
    forms::open(title, 680., form, window, cx);
    name.update(cx, |name, cx| name.focus(window, cx));
}

struct TriggerForm {
    shell: Shell,
    /// The trigger edited and its revision, which the save must still find.
    edits: Option<(Id, u64)>,
    /// The ticket its tickets were part of, and the project that one is in.
    parent: Option<(Id, Id)>,
    agents: Fresh<Agents>,
    /// Every answer but those written in the fields below.
    answers: Answers,
    name: Entity<InputState>,
    when: Entity<When>,
    args: Entity<ArgFields>,
    linked: Entity<InputState>,
    title: Entity<InputState>,
    brief: Entity<TextareaState>,
    acceptance: Entity<TextareaState>,
    conversations: Entity<Finder<Id>>,
    text: Entity<TextareaState>,
    saving: Saving,
}

/// The agent `project` offers first: its default one, or the only one.
fn first_agent(snapshot: &Snapshot, project: Option<Id>) -> Option<String> {
    let mut here = snapshot
        .staffing
        .iter()
        .filter(|staffing| Some(staffing.project) == project);
    let default = here.clone().find(|staffing| staffing.default);
    let only = here.next().filter(|_| here.next().is_none());
    default.or(only).map(|staffing| staffing.agent.clone())
}

impl TriggerForm {
    fn new(
        shell: Shell,
        trigger: Option<&Trigger>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let snapshot = shell.gateway.read(cx).snapshot.clone();
        let answers = match trigger {
            Some(trigger) => Answers::of(trigger, &snapshot.plugins),
            None => {
                let mut projects = snapshot.projects.iter();
                let only = projects.next().filter(|_| projects.next().is_none());
                let project = only.map(|project| project.id);
                Answers {
                    project,
                    agent: first_agent(&snapshot, project),
                    ..Answers::default()
                }
            }
        };
        let schedule = trigger.and_then(|trigger| trigger.source.schedule().cloned());
        let when = cx.new(|cx| When::new(schedule, window, cx));
        cx.observe(&when, |_, _, cx| cx.notify()).detach();
        let args = Self::arguments(&answers, window, cx);
        let template = &answers.template;
        let title = forms::line(template.title.clone(), "", window, cx);
        let brief = forms::text(template.brief.clone(), 3, window, cx);
        let acceptance = forms::text(template.acceptance.join("\n"), 2, window, cx);
        let conversations = finder::finder(
            offered(&snapshot, &answers),
            answers.conversation.as_ref(),
            window,
            cx,
            |form: &mut Self, id, _| form.answers.conversation = Some(id),
        );
        Self {
            edits: trigger.map(|trigger| (trigger.id, trigger.revision)),
            parent: answers.project.zip(answers.template.parent),
            agents: Fresh::default(),
            name: forms::line(answers.name.clone(), "Nightly triage", window, cx),
            when,
            args,
            linked: forms::line(
                answers.filter.link.clone().unwrap_or_default(),
                "Any address or ID",
                window,
                cx,
            ),
            title,
            brief,
            acceptance,
            conversations,
            text: forms::text(answers.text.clone(), 3, window, cx),
            answers,
            shell,
            saving: Saving::default(),
        }
    }

    /// The fields for the check in `answers`, if one sets it off.
    fn arguments(
        answers: &Answers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ArgFields> {
        let spec = match &answers.fires {
            Fires::Check { spec, .. } => Some(spec),
            _ => None,
        };
        let args = cx.new(|cx| ArgFields::new(spec, &answers.inputs, window, cx));
        cx.observe(&args, |_, _, cx| cx.notify()).detach();
        args
    }

    /// Change an answer that no text field holds.
    fn set(&mut self, change: impl FnOnce(&mut Answers), cx: &mut Context<Self>) {
        change(&mut self.answers);
        cx.notify();
    }

    /// Offer the conversations of the agent chosen now.
    fn offer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let snapshot = self.shell.gateway.read(cx).snapshot.clone();
        let all = offered(&snapshot, &self.answers);
        self.answers.conversation = match &all[..] {
            [only] => Some(*only.value()),
            _ => None,
        };
        let chosen = self.answers.conversation.as_ref();
        finder::offer(&self.conversations, all, chosen, window, cx);
        cx.notify();
    }

    /// The ticket its tickets were part of, in the project it is in.
    fn parent_here(&self) -> Option<Id> {
        let (home, parent) = self.parent?;
        (Some(home) == self.answers.project).then_some(parent)
    }

    /// All the answers, with what the fields hold.
    fn answers(&self, cx: &App) -> Answers {
        let mut answers = self.answers.clone();
        answers.name = forms::written(&self.name, cx);
        answers.inputs = self.args.read(cx).inputs(cx);
        let link = forms::written(&self.linked, cx);
        answers.filter.link = (!link.is_empty()).then_some(link);
        answers.template.title = forms::written(&self.title, cx);
        answers.template.brief = forms::whole_text(&self.brief, cx);
        // A criterion may span lines: what nobody changed stays as it was.
        let written = forms::whole_text(&self.acceptance, cx);
        if written != answers.template.acceptance.join("\n") {
            answers.template.acceptance = criteria(&written);
        }
        answers.text = forms::whole_text(&self.text, cx);
        // A ticket is part of one of its own project only.
        if self.parent_here().is_none() {
            answers.template.parent = None;
        }
        let snapshot = &self.shell.gateway.read(cx).snapshot;
        let agent = answers.agent.as_deref();
        let offered = agent_conversations(snapshot, answers.project, agent);
        answers.conversation = still_offered(answers.conversation, &offered);
        answers
    }

    fn schedule(&self, cx: &App) -> Option<Result<Schedule, ScheduleInputError>> {
        self.when.read(cx).schedule(cx)
    }

    fn draft(&self, cx: &App) -> Result<TriggerDraft, Incomplete> {
        self.answers(cx).draft(self.schedule(cx).as_ref())
    }

    /// What it is called, and the project and the agent it works for.
    fn target(&self, snapshot: &Snapshot, cx: &mut Context<Self>) -> Div {
        let projects = snapshot
            .projects
            .iter()
            .map(|project| (Some(project.id), project.name.clone().into()))
            .collect();
        let this = cx.entity().downgrade();
        let project = ui::choice(
            "Project",
            &self.answers.project,
            projects,
            move |project, window, cx| {
                this.update(cx, |form, cx| {
                    let snapshot = form.shell.gateway.read(cx).snapshot.clone();
                    let here = staffed(&snapshot, project);
                    let stays = form.answers.agent.take().filter(|a| here.contains(a));
                    form.answers.project = project;
                    form.answers.agent = stays.or_else(|| first_agent(&snapshot, project));
                    form.offer(window, cx);
                })
                .ok();
            },
        );
        let agents = self.agents.value.as_ref();
        let here = staffed(snapshot, self.answers.project);
        let none = here.is_empty() && self.answers.project.is_some();
        let gone = self
            .answers
            .agent
            .iter()
            .filter(|agent| !here.contains(agent))
            .map(|id| {
                let name = entry::agent(id, agents);
                (Some(id.clone()), format!("{name} (not on this project)"))
            });
        let options = here
            .iter()
            .map(|id| {
                let disabled = agents
                    .and_then(|agents| agents.get(id))
                    .is_some_and(|agent| agent.disabled);
                let mark = if disabled { " (disabled)" } else { "" };
                (
                    Some(id.clone()),
                    format!("{}{mark}", entry::agent(id, agents)),
                )
            })
            .chain(gone)
            .map(|(id, name)| (id, name.into()))
            .collect();
        let this = cx.entity().downgrade();
        let agent = ui::choice(
            "Agent",
            &self.answers.agent,
            options,
            move |agent, window, cx| {
                this.update(cx, |form, cx| {
                    form.answers.agent = agent;
                    form.offer(window, cx);
                })
                .ok();
            },
        );
        let name = forms::line_field("Name", None, &self.name, cx);
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .gap_4()
                    .child(name.flex_1().min_w(px(200.)))
                    .child(forms::beside(
                        vec![("Project", project), ("Agent", agent)],
                        cx,
                    )),
            )
            .when(none, |target| {
                target.child(ui::small(
                    "No agent works on this project yet. Put one on it in Agents.",
                    cx,
                ))
            })
    }

    /// What sets it off, with the fields that needs.
    fn fires(&self, snapshot: &Snapshot, cx: &mut Context<Self>) -> Div {
        let choices = fire_choices(&snapshot.plugins, &self.answers.fires);
        let options = choices
            .iter()
            .map(|(fires, label)| (fires.key(), label.clone().into()))
            .collect();
        let this = cx.entity().downgrade();
        let choice = ui::choice(
            "Starts",
            &self.answers.fires.key(),
            options,
            move |key, window, cx| {
                let picked = choices.iter().find(|(fires, _)| fires.key() == key);
                let Some((fires, _)) = picked.cloned() else {
                    return;
                };
                this.update(cx, |form, cx| {
                    form.answers.fire_on(fires);
                    form.args = Self::arguments(&form.answers, window, cx);
                    cx.notify();
                })
                .ok();
            },
        );
        let fields =
            forms::fields().child(forms::field("Starts", None, div().flex().child(choice), cx));
        match &self.answers.fires {
            Fires::Clock => fields.child(self.when.clone()),
            Fires::Heartbeat => fields.child(self.when.clone()).child(ui::small(
                "Reads HEARTBEAT.md at the project’s root each time. An empty checklist does nothing.",
                cx,
            )),
            Fires::Check { spec, .. } => {
                let answers = self.answers(cx);
                fields
                    .child(self.when.clone())
                    .child(ui::small(
                        format!("{} When it finds nothing, nothing happens.", spec.description),
                        cx,
                    ))
                    .child(self.args.clone())
                    .children(
                        answers
                            .arguments(spec)
                            .err()
                            .map(|error| ui::small(error.to_string(), cx)),
                    )
            }
            Fires::TicketChange => fields.child(self.changes(cx)).child(self.filter(snapshot, cx)),
        }
    }

    /// The ways a ticket changes that set it off.
    fn changes(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.entity().downgrade();
        let checks = ui::checks(
            "changes",
            ticket_changes(),
            &self.answers.changes,
            move |kind, on, _, cx| {
                this.update(cx, |form, cx| {
                    form.set(
                        |answers| {
                            if on {
                                answers.changes.insert(kind);
                            } else {
                                answers.changes.remove(&kind);
                            }
                        },
                        cx,
                    );
                })
                .ok();
            },
        );
        forms::field("When a ticket of the project is", None, checks, cx)
    }

    /// The tickets it keeps to.
    fn filter(&self, snapshot: &Snapshot, cx: &mut Context<Self>) -> Div {
        let filter = &self.answers.filter;
        let kinds = TicketKind::ALL.map(|kind| (Some(kind), kind.label().into()));
        let this = cx.entity().downgrade();
        let kind = ui::choice(
            "Only of kind",
            &filter.kind,
            [(None, "Any".into())].into_iter().chain(kinds).collect(),
            move |kind, _, cx| {
                this.update(cx, |form, cx| form.set(|a| a.filter.kind = kind, cx))
                    .ok();
            },
        );
        let levels = TicketPriority::ALL.map(|level| (Some(level), level.label().into()));
        let this = cx.entity().downgrade();
        let priority = ui::choice(
            "Only with priority",
            &filter.priority,
            [(None, "Any".into())].into_iter().chain(levels).collect(),
            move |level, _, cx| {
                this.update(cx, |form, cx| form.set(|a| a.filter.priority = level, cx))
                    .ok();
            },
        );
        let assignee = self.party(
            "Only assigned to",
            &filter.assignee,
            snapshot,
            cx,
            |a, who| {
                a.filter.assignee = who;
            },
        );
        let owner = self.party("Only owned by", &filter.owner, snapshot, cx, |a, who| {
            a.filter.owner = who;
        });
        let mut choices = vec![
            ("Only of kind", kind),
            ("Only with priority", priority),
            ("Only assigned to", assignee),
            ("Only owned by", owner),
        ];
        if filter.parent.is_some() {
            let this = cx.entity().downgrade();
            let options = vec![
                (None, "Any".into()),
                (filter.parent, "The ticket set before".into()),
            ];
            let parent = ui::choice(
                "Only part of",
                &filter.parent,
                options,
                move |parent, _, cx| {
                    this.update(cx, |form, cx| form.set(|a| a.filter.parent = parent, cx))
                        .ok();
                },
            );
            choices.push(("Only part of", parent));
        }
        forms::fields()
            .child(forms::beside(choices, cx))
            .child(forms::line_field("Only linked to", None, &self.linked, cx))
    }

    /// Whom a ticket must be with: anyone, the user or an agent.
    fn party(
        &self,
        what: &'static str,
        chosen: &Option<Party>,
        snapshot: &Snapshot,
        cx: &mut Context<Self>,
        set: fn(&mut Answers, Option<Party>),
    ) -> AnyElement {
        let agents = self.agents.value.as_ref();
        let mut parties = vec![Party::User];
        parties.extend(
            staffed(snapshot, self.answers.project)
                .into_iter()
                .map(Party::Agent),
        );
        if let Some(who) = chosen.as_ref().filter(|who| !parties.contains(who)) {
            parties.push(who.clone());
        }
        let options = tickets::named(&parties, agents)
            .into_iter()
            .map(|(party, name)| (Some(party), name));
        let options = [(None, "Anyone".into())].into_iter().chain(options);
        let this = cx.entity().downgrade();
        ui::choice(what, chosen, options.collect(), move |who, _, cx| {
            this.update(cx, |form, cx| form.set(|answers| set(answers, who), cx))
                .ok();
        })
    }

    fn ticket(&self, cx: &mut Context<Self>) -> Div {
        let template = &self.answers.template;
        let this = cx.entity().downgrade();
        let kind = ui::choice(
            "Kind",
            &template.kind,
            TicketKind::ALL.map(|k| (k, k.label().into())).to_vec(),
            move |kind, _, cx| {
                this.update(cx, |form, cx| form.set(|a| a.template.kind = kind, cx))
                    .ok();
            },
        );
        let this = cx.entity().downgrade();
        let priority = ui::choice(
            "Priority",
            &template.priority,
            TicketPriority::ALL.map(|p| (p, p.label().into())).to_vec(),
            move |priority, _, cx| {
                this.update(cx, |form, cx| {
                    form.set(|a| a.template.priority = priority, cx);
                })
                .ok();
            },
        );
        let mut choices = vec![("Kind", kind), ("Priority", priority)];
        let parent = self.parent_here();
        if let Some(parent) = parent {
            let this = cx.entity().downgrade();
            let options = vec![
                (Some(parent), "The ticket set before".into()),
                (None, "No ticket".into()),
            ];
            let part_of = ui::choice("Part of", &template.parent, options, move |id, _, cx| {
                this.update(cx, |form, cx| form.set(|a| a.template.parent = id, cx))
                    .ok();
            });
            choices.push(("Part of", part_of));
        }
        let left = template.parent.is_some() && parent.is_none();
        let links = template.links.len();
        forms::fields()
            .child(forms::line_field("Ticket title", None, &self.title, cx))
            .child(forms::text_field(
                "Brief",
                Some("What is wanted and why. What set it off is added below it."),
                &self.brief,
                cx,
            ))
            .child(forms::text_field(
                "Acceptance criteria",
                Some("One a line."),
                &self.acceptance,
                cx,
            ))
            .child(forms::beside(choices, cx))
            .when(left, |fields| {
                fields.child(ui::small(
                    "The ticket these were part of is in the other project, so they will be part of none.",
                    cx,
                ))
            })
            .child(ui::check(
                "While its ticket is open, comment on it instead of opening another",
                self.answers.coalesce,
                cx.listener(|form, on: &bool, _, cx| {
                    let on = *on;
                    form.set(|answers| answers.coalesce = on, cx);
                }),
            ))
            .when(links > 0, |fields| {
                let links = ui::count(links, "link stays as it is", "links stay as they are");
                fields.child(ui::small(format!("Its {links}."), cx))
            })
    }

    fn message(&self, snapshot: &Snapshot, cx: &mut Context<Self>) -> Div {
        let offered = offered(snapshot, &self.answers);
        let hint = if self.answers.fires.checks() {
            "Optional. What the check reports follows it."
        } else {
            "Sent as if you typed it."
        };
        let conversation = if offered.is_empty() && self.answers.agent.is_some() {
            ui::small(
                "The agent has no conversation on this project yet. Start one in Agents.",
                cx,
            )
            .into_any_element()
        } else {
            finder::field("Conversation", &self.conversations)
        };
        let destinations = post_destinations(&snapshot.settings.messengers);
        let deliver_to = &self.answers.deliver_to;
        let options = post_choices(&destinations, deliver_to.as_deref())
            .into_iter()
            .map(|(to, label)| (to, label.into()))
            .collect();
        let this = cx.entity().downgrade();
        let posting = ui::choice("Post replies to", deliver_to, options, move |to, _, cx| {
            this.update(cx, |form, cx| form.set(|a| a.deliver_to = to, cx))
                .ok();
        });
        forms::fields()
            .child(forms::field("Conversation", None, conversation, cx))
            .child(forms::text_field("Message", Some(hint), &self.text, cx))
            .child(forms::field(
                "Post replies to",
                Some("A webhook, or an allowed chat of a connected messenger."),
                div().flex().child(posting),
                cx,
            ))
    }
}

/// The conversations of the agent in `answers` on its project.
fn offered(snapshot: &Snapshot, answers: &Answers) -> Vec<Named<Id>> {
    agent_conversations(snapshot, answers.project, answers.agent.as_deref())
        .into_iter()
        .map(|(id, title)| Named::new(id, title))
        .collect()
}

impl Form for TriggerForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        let answers = self.answers(cx);
        answers
            .gaps(self.schedule(cx).as_ref())
            .into_iter()
            .map(|gap| match gap {
                Incomplete::Name => "a name",
                Incomplete::Target if answers.project.is_none() => "a project",
                Incomplete::Target => "an agent",
                Incomplete::Unscheduled | Incomplete::Schedule(_) => "a time",
                Incomplete::Argument(_) => "the check’s values",
                Incomplete::Changes => "a ticket change",
                Incomplete::Title => "a ticket title",
                Incomplete::Conversation => "a conversation",
                Incomplete::Text => "a message",
            })
            .collect()
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(draft) = self.draft(cx) else {
            return;
        };
        let command = match self.edits {
            Some((id, expected_revision)) => Command::EditTrigger {
                id,
                expected_revision,
                draft,
            },
            None => Command::AddTrigger { draft },
        };
        let gateway = self.shell.gateway.clone();
        let doing = "Saving the trigger";
        forms::save(self, &gateway, doing, command, window, cx, |_, _, _| {});
    }
}

impl Render for TriggerForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let gateway = self.shell.gateway.clone();
        gateway::keep_fresh(
            self,
            &gateway,
            |form| &mut form.agents,
            |_| Command::Agents,
            gateway::agents,
            cx,
        );
        let snapshot = gateway.read(cx).snapshot.clone();
        let this = cx.entity().downgrade();
        let does = ui::segmented(
            "does",
            self.answers.does,
            &Does::ALL.map(|does| (does, does.label())),
            move |does, _, cx| {
                this.update(cx, |form, cx| form.set(|answers| answers.does = does, cx))
                    .ok();
            },
            cx,
        );
        let then = match self.answers.does {
            Does::OpenTicket => self.ticket(cx),
            Does::Message => self.message(&snapshot, cx),
        };
        let verb = if self.edits.is_some() {
            "Save"
        } else {
            "Add trigger"
        };
        let (target, fires) = (self.target(&snapshot, cx), self.fires(&snapshot, cx));
        forms::fields()
            .child(target)
            .child(fires)
            .child(forms::field("Then", None, does, cx))
            .child(then)
            .child(forms::footer(self, verb, cx))
    }
}
