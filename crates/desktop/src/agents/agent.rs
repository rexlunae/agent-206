//! One agent: what it is for, the projects it works on, its tickets and its
//! definition, with the ways to talk to it and to change it.
use super::{AgentsPage, Shown, access, avatar, form};
use crate::gateway::{self, Fresh};
use crate::models;
use crate::pages::Shell;
use crate::tickets;
use crate::ui::{self, Colors, Pressable as _, Tone};
use crate::vault::leases::{self, Leases, Of};
use crate::watchers::{self, About};
use a206_core::agents::Function;
use a206_core::tickets::{Party, TicketSummary};
use a206_core::words::{asked_by, held_up, party_name};
use a206_core::{
    Agent, AgentQueue, Agents, Capability, Command, ErrorReport, Reply, Snapshot, Staffing,
};
use future_css_gpui::IconName;
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::text::TextView;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, ClickEvent, Context, Div, Entity, FontWeight, SharedString, WeakEntity, Window,
    div, px,
};
use std::collections::BTreeSet;

pub struct AgentView {
    pub shell: Shell,
    page: WeakEntity<AgentsPage>,
    pub id: String,
    agent: Fresh<Agent>,
    queue: Fresh<AgentQueue>,
    /// The other agents, by whose names its team shows.
    agents: Fresh<Agents>,
    /// What it lent, and what it was lent.
    lent: Entity<Leases>,
    busy: bool,
    /// What was not done, and why.
    failure: Option<(SharedString, ErrorReport)>,
}

fn definition(reply: Reply) -> Result<Agent, ErrorReport> {
    match reply {
        Reply::Agent(agent) => Ok(*agent),
        _ => Err(gateway::unexpected("an agent")),
    }
}

fn queue(reply: Reply) -> Result<AgentQueue, ErrorReport> {
    match reply {
        Reply::AgentQueue(queue) => Ok(*queue),
        _ => Err(gateway::unexpected("an agent’s queue")),
    }
}

impl AgentView {
    pub fn new(
        shell: Shell,
        page: WeakEntity<AgentsPage>,
        id: String,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        let lent = cx.new(|cx| Leases::new(shell.clone(), Of::Agent(id.clone()), cx));
        cx.observe(&lent, |_, _, cx| cx.notify()).detach();
        Self {
            shell,
            page,
            id,
            agent: Fresh::default(),
            queue: Fresh::default(),
            agents: Fresh::default(),
            lent,
            busy: false,
            failure: None,
        }
    }

    pub fn reread(&mut self, cx: &mut Context<Self>) {
        self.agent.again();
        self.queue.again();
        self.agents.again();
        cx.notify();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let gateway = self.shell.gateway.clone();
        gateway::keep_fresh(
            self,
            &gateway,
            |this| &mut this.agent,
            |this| Command::Agent {
                id: this.id.clone(),
            },
            definition,
            cx,
        );
        gateway::keep_fresh(
            self,
            &gateway,
            |this| &mut this.queue,
            |this| Command::AgentQueue {
                agent: this.id.clone(),
            },
            queue,
            cx,
        );
        gateway::keep_fresh(
            self,
            &gateway,
            |this| &mut this.agents,
            |_| Command::Agents,
            gateway::agents,
            cx,
        );
    }

    /// Send a change of the agent or where it works. `what` says what was
    /// not done should it be refused.
    pub fn change(
        &mut self,
        what: impl Into<SharedString>,
        command: Command,
        window: &Window,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
    ) {
        if std::mem::replace(&mut self.busy, true) {
            return;
        }
        let what = what.into();
        self.failure = None;
        let gateway = self.shell.gateway.clone();
        gateway::change(
            &gateway,
            "Changing the agent",
            command,
            window,
            cx,
            move |this, result, _, cx| {
                this.busy = false;
                match result {
                    Ok(_) => done(this, cx),
                    Err(report) => this.failure = Some((what, report)),
                }
                // Whatever came of it, the files may have changed.
                this.reread_page(cx);
            },
        );
        cx.notify();
    }

    /// Read everything on the page again, once this view is free: it is
    /// part of what is read.
    fn reread_page(&self, cx: &mut Context<Self>) {
        let page = self.page.clone();
        cx.defer(move |cx| {
            page.update(cx, |page, cx| page.reread(cx)).ok();
        });
    }

    fn toggle(&mut self, agent: &Agent, window: &Window, cx: &mut Context<Self>) {
        let mut draft = agent.definition.clone();
        draft.disabled = !draft.disabled;
        let what = if draft.disabled {
            format!("{} was not disabled", draft.name)
        } else {
            format!("{} was not enabled", draft.name)
        };
        let command = Command::SaveAgent {
            draft,
            expected_digest: Some(agent.digest.clone()),
        };
        self.change(what, command, window, cx, |_, _| {});
    }

    fn delete(&self, agent: &Agent, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let agent = agent.clone();
        let name = &agent.definition.name;
        ui::confirm(
            format!("Delete {name}?"),
            "Its past conversations stay, but never run again. Take it off its projects and close or reassign its tickets first.",
            "Delete",
            window,
            cx,
            move |window, cx| {
                let command = Command::DeleteAgent {
                    id: agent.id().to_owned(),
                    expected_digest: agent.digest.clone(),
                };
                let what = format!("{} was not deleted", agent.definition.name);
                this.update(cx, |this, cx| {
                    this.change(what, command, window, cx, |this, cx| {
                        let page = this.page.clone();
                        cx.defer(move |cx| {
                            page.update(cx, |page, _| page.shown = None).ok();
                        });
                    });
                })
                .ok();
            },
        );
    }

    /// Start a conversation with it, on the one project it works on or on
    /// the one chosen.
    fn talk(
        &self,
        agent: &Agent,
        projects: Vec<(a206_core::Id, SharedString)>,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let ready = self.shell.gateway.read(cx).ready();
        if projects.is_empty() || agent.definition.disabled {
            return None;
        }
        let (shell, id) = (self.shell.clone(), self.id.clone());
        let name = agent.definition.name.clone();
        let start = move |project, window: &mut Window, cx: &mut gpui_kit::App| {
            let command = Command::StartAgentConversation {
                project,
                agent: id.clone(),
                title: name.clone(),
            };
            shell.start("Starting a conversation", command, window, cx);
        };
        if let [(project, _)] = projects[..] {
            return Some(ui::button(
                &self.id,
                "Start a chat",
                ButtonVariant::Primary,
                ready,
                move |_, window, cx| start(project, window, cx),
            ));
        }
        Some(ui::act_menu(
            "Start a chat",
            true,
            ready,
            cx,
            move |mut menu, _, _| {
                for (project, name) in &projects {
                    let (project, start) = (*project, start.clone());
                    let label = format!("On {name}");
                    menu = menu.item(
                        ui::menu_item(label)
                            .on_click(move |_, window, cx| start(project, window, cx)),
                    );
                }
                menu
            },
        ))
    }

    fn actions(&self, agent: &Agent, snapshot: &Snapshot, cx: &mut Context<Self>) -> Div {
        let ready = !self.busy && self.shell.gateway.read(cx).ready();
        let projects = access::projects(&self.id, snapshot)
            .into_iter()
            .map(|(name, staffing)| (staffing.project, name))
            .collect();
        let this = cx.entity().downgrade();
        let shown = agent.clone();
        let (shell, id) = (self.shell.clone(), self.id.clone());
        let more = ui::more("More", ready, move |menu, _, _| {
            let (toggled, toggling) = (shown.clone(), this.clone());
            let (deleted, deleting) = (shown.clone(), this.clone());
            let toggle = if shown.definition.disabled {
                "Enable"
            } else {
                "Disable"
            };
            menu.item(ui::menu_item(toggle).on_click(move |_, window, cx| {
                toggling
                    .update(cx, |this, cx| this.toggle(&toggled, window, cx))
                    .ok();
            }))
            .item(watchers::entry(&shell, About::Agent(id.clone())))
            .item(ui::menu_item("Delete…").on_click(move |_, window, cx| {
                deleting
                    .update(cx, |this, cx| this.delete(&deleted, window, cx))
                    .ok();
            }))
        });
        div()
            .flex()
            .items_center()
            .gap_2()
            .children(self.talk(agent, projects, cx))
            .child(ui::button(
                &self.id,
                "Edit",
                ButtonVariant::Secondary,
                ready,
                cx.listener(|this, _, window, cx| this.edit(window, cx)),
            ))
            .child(more)
    }

    /// Read the agent again, then open it for editing.
    fn edit(&mut self, window: &Window, cx: &mut Context<Self>) {
        let gateway = self.shell.gateway.clone();
        gateway::read_first(
            self,
            &gateway,
            |this| &mut this.agent,
            |this, line| {
                let id = this.id.clone();
                async move { line.ask(Command::Agent { id }).await.and_then(definition) }
            },
            window,
            cx,
            |this, window, cx| {
                let agent = this.agent.value.clone();
                this.page
                    .update(cx, |page, cx| form::open(page, agent, window, cx))
                    .ok();
            },
        );
    }

    /// Its tickets in the groups it works them in.
    fn tickets(&self, cx: &mut Context<Self>) -> Div {
        let agents = self.agents.value.as_ref();
        let Some(queue) = &self.queue.value else {
            let words = match &self.queue.failure {
                Some(report) => ui::problem("Its tickets were not read", report, cx),
                None => ui::muted("Reading its tickets…", cx),
            };
            return ui::card("Tickets", words, cx);
        };
        let busy = format!(
            "Tickets · working {} of at most {} at once",
            queue.active_count, queue.max_active
        );
        if queue.is_empty() {
            let words = "Tickets it holds or reviews show here.";
            return ui::card(busy, ui::muted(words, cx), cx);
        }
        let asked = |tickets: &[TicketSummary]| -> Vec<(TicketSummary, String)> {
            tickets
                .iter()
                .map(|ticket| (ticket.clone(), asked_by(ticket, agents)))
                .collect()
        };
        let with = |tickets: &[TicketSummary], words: &str, who: fn(&TicketSummary) -> &Party| {
            tickets
                .iter()
                .map(|ticket| {
                    let who = party_name(who(ticket), agents);
                    (ticket.clone(), format!("{words} {who}"))
                })
                .collect()
        };
        let groups: [(&'static str, Vec<(TicketSummary, String)>); 6] = [
            ("Active", asked(&queue.active)),
            ("Ready, next first", asked(&queue.ready)),
            (
                "Waiting",
                queue
                    .waiting
                    .iter()
                    .map(|w| (w.ticket.clone(), held_up(w.on.as_ref(), w.blocked)))
                    .collect(),
            ),
            (
                "In review",
                with(&queue.in_review, "Reviewed by", |t| &t.assignee),
            ),
            ("Reviewing", with(&queue.reviewing, "For", |t| &t.owner)),
            ("Recently closed", asked(&queue.recently_closed)),
        ];
        let mut body = div().flex().flex_col().gap_3();
        for (heading, tickets) in groups {
            if tickets.is_empty() {
                continue;
            }
            let mut group = div()
                .flex()
                .flex_col()
                .child(ui::small(heading, cx).font_weight(FontWeight::MEDIUM));
            for (ticket, words) in tickets {
                group = group.child(tickets::row(&self.shell, &ticket, &words, cx));
            }
            body = body.child(group);
        }
        ui::card(busy, body, cx)
    }

    /// Other agents by name, each of which opens.
    fn people(&self, ids: &[String], cx: &Context<Self>) -> Div {
        if ids.is_empty() {
            return div().child("No one");
        }
        let agents = self.agents.value.as_ref();
        let color = Colors::of(cx).accent_text;
        let links = ids.iter().map(|id| {
            let (page, id) = (self.page.clone(), id.clone());
            let name = party_name(&Party::Agent(id.clone()), agents);
            let selector = format!("opens:{name}");
            div()
                .id(SharedString::from(format!("opens-{id}")))
                .debug_selector(move || selector)
                .pressable(cx)
                .text_color(color)
                .child(name)
                .on_click(move |_: &ClickEvent, _, cx| {
                    let id = id.clone();
                    page.update(cx, |page, cx| page.show(Shown::Agent(id), cx))
                        .ok();
                })
        });
        div().flex().flex_wrap().gap_x_3().children(links)
    }

    /// Its definition, beside its work.
    fn about(&self, agent: &Agent, cx: &mut Context<Self>) -> Div {
        let d = &agent.definition;
        let agents = self.agents.value.as_ref();
        let list = |items: Vec<String>| SharedString::from(items.join(", "));
        let capabilities =
            |set: &BTreeSet<Capability>, none: &'static str, tone, cx: &Context<Self>| {
                if set.is_empty() {
                    return div().child(none);
                }
                ui::chips(set.iter().map(|c| c.label().into()), tone, cx)
            };
        let model = match &d.model {
            Some(model) => {
                let snapshot = &self.shell.gateway.read(cx).snapshot;
                div().child(models::named(model, snapshot))
            }
            None => {
                div()
                    .flex()
                    .child(ui::chip("Not chosen, so it cannot work", Tone::Warning, cx))
            }
        };
        let most = match &d.capabilities {
            None => div().child(format!("Everything {} allows", d.function.label())),
            Some(_) => capabilities(&agent.ceiling(), "Nothing", Tone::Info, cx),
        };
        let everywhere = agent.holds(&BTreeSet::new());
        let mut facts = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(ui::fact(
                "Function",
                div()
                    .child(d.function.label())
                    .child(ui::small(Function::purpose(d.function), cx)),
                cx,
            ))
            .child(ui::fact("Model", model, cx));
        if let Some(effort) = &d.effort {
            facts = facts.child(ui::fact("Reasoning effort", effort.clone(), cx));
        }
        if !d.helper_models.is_empty() {
            let models = d.helper_models.iter().map(ToString::to_string).collect();
            facts = facts.child(ui::fact("Models for its helpers", list(models), cx));
        }
        facts = facts
            .child(ui::fact("The most it may do", most, cx))
            .child(ui::fact(
                "On every project",
                capabilities(
                    &everywhere,
                    "Only what each project grants",
                    Tone::Success,
                    cx,
                ),
                cx,
            ));
        if !d.tool_permissions.is_empty() {
            let tools = d
                .tool_permissions
                .iter()
                .map(|(tool, setting)| format!("{tool}: {}", setting.label()))
                .collect();
            facts = facts.child(ui::fact("Tool settings", list(tools), cx));
        }
        // A manager's team is whom it hands tickets to (AGT-090).
        let team = match d.function {
            Function::Manage => "Its team",
            _ => "Hands tickets to",
        };
        let managers = agents.into_iter().flat_map(|agents| agents.managers(&d.id));
        let managers: Vec<String> = managers.map(|manager| manager.id.clone()).collect();
        if !managers.is_empty() {
            facts = facts.child(ui::fact("Managed by", self.people(&managers, cx), cx));
        }
        facts = facts
            .child(ui::fact(team, self.people(&d.routes, cx), cx))
            .child(ui::fact("Reviewed by", self.people(&d.reviewers, cx), cx));
        if !d.skills.is_empty() {
            facts = facts.child(ui::fact("Skills", list(d.skills.clone()), cx));
        }
        if !d.accepts_from.is_empty() {
            let gateways = list(d.accepts_from.clone());
            facts = facts.child(ui::fact("Takes tickets from gateways", gateways, cx));
        }
        facts = facts.child(ui::fact(
            "ID",
            div()
                .font_family(ui::mono(cx))
                .text_xs()
                .child(d.id.clone()),
            cx,
        ));
        ui::card("About", facts, cx)
    }

    /// Its staffing records, each with its project's name.
    fn projects(&self, agent: &Agent, snapshot: &Snapshot, cx: &mut Context<Self>) -> Div {
        let ready = !self.busy && self.shell.gateway.read(cx).ready();
        let staffed = access::projects(&self.id, snapshot);
        let free = snapshot.projects.len() > staffed.len();
        let added = agent.clone();
        let add = ui::button(
            &self.id,
            "Add to a project",
            ButtonVariant::Secondary,
            ready && free,
            cx.listener(move |this, _, window, cx| {
                access::open(&this.shell, &added, None, window, cx);
            }),
        );
        let mut rows = div().flex().flex_col().gap_1();
        if staffed.is_empty() {
            let words = if snapshot.projects.is_empty() {
                "Make a project first. An agent works only on projects it is added to."
            } else {
                "It works on no project yet, so it takes no tickets and starts no chats."
            };
            rows = rows.child(ui::muted(words, cx));
        }
        for (name, staffing) in staffed {
            rows = rows.child(self.project(agent, name, &staffing, ready, cx));
        }
        ui::card_with("Works on", Some(add), rows, cx)
    }

    fn project(
        &self,
        agent: &Agent,
        name: SharedString,
        staffing: &Staffing,
        ready: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let this = cx.entity().downgrade();
        let id = staffing.project;
        let (shown, opened) = (staffing.clone(), staffing.clone());
        let (edited, project) = (agent.clone(), name.clone());
        let more = ui::more(format!("staffing:{name}"), ready, move |mut menu, _, _| {
            let on =
                |act: fn(&mut Self, &Staffing, &SharedString, &mut Window, &mut Context<Self>)| {
                    let (this, staffing, project) = (this.clone(), shown.clone(), project.clone());
                    move |_: &ClickEvent, window: &mut Window, cx: &mut gpui_kit::App| {
                        this.update(cx, |this, cx| act(this, &staffing, &project, window, cx))
                            .ok();
                    }
                };
            if shown.default {
                menu = menu.item(
                    ui::menu_item("Take its personality from SOUL.md…").on_click(on(Self::propose)),
                );
            } else {
                menu =
                    menu.item(ui::menu_item("Make it the default agent").on_click(on(Self::lead)));
            }
            menu.item(ui::menu_item("Take it off the project…").on_click(on(Self::leave)))
        });
        div()
            .flex()
            .items_center()
            .gap_2()
            .min_h(px(44.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_sm()
                            .child(div().font_weight(FontWeight::MEDIUM).child(name.clone()))
                            .when(staffing.default, |row| {
                                row.child(ui::chip("Default agent", Tone::Success, cx))
                            }),
                    )
                    .child(ui::small(staffing.summary(), cx)),
            )
            .child(ui::button(
                id,
                "Access",
                ButtonVariant::Secondary,
                ready,
                cx.listener(move |this, _, window, cx| {
                    access::open(&this.shell, &edited, Some(opened.clone()), window, cx);
                }),
            ))
            .child(more)
    }

    /// Make it the agent `project` offers first.
    fn lead(
        &mut self,
        staffing: &Staffing,
        project: &SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut lead = Staffing {
            default: true,
            ..staffing.clone()
        };
        // An older record may grant what is an agent's everywhere now; the
        // gateway takes no such record again.
        lead.capabilities.retain(|c| c.toward_project());
        let command = Command::SetStaffing {
            staffing: lead,
            expected: Some(staffing.clone()),
        };
        let what = format!("It is not the default agent of {project}");
        self.change(what, command, window, cx, |_, _| {});
    }

    fn leave(
        &mut self,
        staffing: &Staffing,
        project: &SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity().downgrade();
        let (staffing, project) = (staffing.clone(), project.clone());
        ui::confirm(
            format!("Take it off {project}?"),
            "Its runs there stop. Its open tickets there wait until you give them to someone else.",
            "Take it off",
            window,
            cx,
            move |window, cx| {
                let command = Command::RemoveStaffing {
                    expected: staffing.clone(),
                };
                let what = format!("It still works on {project}");
                this.update(cx, |this, cx| {
                    this.change(what, command, window, cx, |_, _| {});
                })
                .ok();
            },
        );
    }

    /// Read the project's `SOUL.md` and `IDENTITY.md` into the form, to
    /// review and save.
    fn propose(
        &mut self,
        staffing: &Staffing,
        project: &SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let gateway = self.shell.gateway.clone();
        let command = Command::PersonalityProposal {
            project: staffing.project,
        };
        let what = format!("The personality of {project} was not read");
        gateway::change(
            &gateway,
            "Reading the personality",
            command,
            window,
            cx,
            move |this, result, window, cx| {
                let proposal = result.and_then(|reply| match reply {
                    Reply::PersonalityProposal(proposal) => Ok(proposal),
                    _ => Err(gateway::unexpected("a personality")),
                });
                match proposal {
                    Ok(proposal) => {
                        let page = this.page.clone();
                        window.defer(cx, move |window, cx| {
                            page.update(cx, |page, cx| {
                                form::propose(page, *proposal, window, cx);
                            })
                            .ok();
                        });
                    }
                    Err(report) => this.failure = Some((what.into(), report)),
                }
            },
        );
    }
}

/// Words the agent is given, as written.
fn words(
    id: &'static str,
    title: &'static str,
    text: &str,
    cx: &Context<AgentView>,
) -> Option<Div> {
    let text = text.trim();
    (!text.is_empty()).then(|| {
        let text = TextView::markdown(id, text.to_owned()).selectable(true);
        ui::card(title, div().text_sm().child(text), cx)
    })
}

impl Render for AgentView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh(cx);
        let Some(agent) = self.agent.value.clone() else {
            let body = match &self.agent.failure {
                Some(report) => ui::problem("The agent was not read", report, cx),
                None => ui::muted("Reading the agent…", cx),
            };
            return ui::page("agent-page", IconName::User, "Agent", div(), body, cx);
        };
        let snapshot = self.shell.gateway.read(cx).snapshot.clone();
        let d = &agent.definition;
        let mut left = div().flex_1().min_w_0().flex().flex_col().gap_4();
        let mark = avatar(&d.name, d.avatar.as_deref(), px(40.), cx);
        left = left.child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(mark)
                .child(div().flex_1().min_w_0().text_sm().child(d.role.clone())),
        );
        if d.disabled {
            left = left.child(div().flex().child(ui::status_pill(
                "Disabled: it takes no new tickets or chats",
                Tone::Warning,
                cx,
            )));
        }
        if let Some((what, report)) = &self.failure {
            left = left.child(ui::problem(what, report, cx));
        }
        if let Some(report) = &self.agent.failure {
            left = left.child(ui::problem("The agent was not read again", report, cx));
        }
        let left = left
            .child(self.projects(&agent, &snapshot, cx))
            .child(self.tickets(cx))
            .children(leases::any(&self.lent, cx))
            .children(words(
                "agent-personality",
                "Personality",
                d.personality.as_deref().unwrap_or_default(),
                cx,
            ))
            .children(words(
                "agent-instructions",
                "Instructions",
                &d.instructions,
                cx,
            ));
        let body = div()
            .flex()
            .items_start()
            .gap_4()
            .child(left)
            .child(div().w(px(300.)).flex_none().child(self.about(&agent, cx)));
        let actions = self.actions(&agent, &snapshot, cx);
        ui::page(
            "agent-page",
            IconName::User,
            d.name.clone(),
            actions,
            body,
            cx,
        )
    }
}
