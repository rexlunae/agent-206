//! The form that makes an agent or edits one: who it is, its instructions,
//! what it may do and whom it works with.
use super::{AgentsPage, Shown, in_order};
use crate::forms::{self, Form, Saving};
use crate::gateway::{self, Fresh, Gateway};
use crate::models::{self, Models};
use crate::ui::{self, Tone};
use a206_core::agents::{MAX_ACTIVE, grantable_everywhere, narrow};
use a206_core::peers::Peer;
use a206_core::profiles::{id_for, valid_id};
use a206_core::{
    Agent, AgentDraft, AgentModel, Agents, Capability, Command, Function, PersonalityProposal,
    Reply, SkillSummary,
};
use gpui_kit::assets::IconName as KitIcon;
use gpui_kit::component::Sizable;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Div, Entity, SharedString, WeakEntity, Window, div, px};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Who,
    Words,
    Access,
    Team,
}

/// Open the form on `agent`, or on a new one.
pub fn open(
    page: &AgentsPage,
    agent: Option<Agent>,
    window: &mut Window,
    cx: &mut Context<AgentsPage>,
) {
    show(page, agent, Part::Who, window, cx);
}

/// Open the form on the agent of `proposal`, with the personality it
/// proposes in place of its own.
pub fn propose(
    page: &AgentsPage,
    proposal: PersonalityProposal,
    window: &mut Window,
    cx: &mut Context<AgentsPage>,
) {
    let mut agent = proposal.agent;
    agent.definition.personality = Some(proposal.personality);
    show(page, Some(agent), Part::Words, window, cx);
}

fn show(
    page: &AgentsPage,
    agent: Option<Agent>,
    part: Part,
    window: &mut Window,
    cx: &mut Context<AgentsPage>,
) {
    let gateway = page.shell.gateway.clone();
    let owner = cx.entity().downgrade();
    let heading = agent.as_ref().map_or_else(
        || SharedString::from("New agent"),
        |agent| format!("Edit {}", agent.definition.name).into(),
    );
    let form = cx.new(|cx| AgentForm::new(gateway, owner, agent, part, window, cx));
    let field = match part {
        Part::Who => Some(form.read(cx).name.clone()),
        _ => None,
    };
    forms::open(heading, 680., form, window, cx);
    if let Some(field) = field {
        field.update(cx, |field, cx| field.focus(window, cx));
    }
}

struct AgentForm {
    gateway: Entity<Gateway>,
    page: WeakEntity<AgentsPage>,
    part: Part,
    /// The version edited, which the save must still find.
    digest: Option<String>,
    /// The choices made so far; the words are in the fields.
    draft: AgentDraft,
    name: Entity<InputState>,
    id: Entity<InputState>,
    /// The ID taken from the name, which follows it until the user writes
    /// another.
    suggested: String,
    avatar: Entity<InputState>,
    role: Entity<TextareaState>,
    personality: Entity<TextareaState>,
    instructions: Entity<TextareaState>,
    model: Models,
    helper: Models,
    agents: Fresh<Agents>,
    skills: Fresh<Vec<SkillSummary>>,
    peers: Fresh<Vec<Peer>>,
    saving: Saving,
}

impl AgentForm {
    fn new(
        gateway: Entity<Gateway>,
        page: WeakEntity<AgentsPage>,
        agent: Option<Agent>,
        part: Part,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let snapshot = gateway.read(cx).snapshot.clone();
        let digest = agent.as_ref().map(|agent| agent.digest.clone());
        let draft = agent.map_or_else(
            || AgentDraft {
                model: AgentModel::suggested(&snapshot),
                ..AgentDraft::blank()
            },
            |agent| agent.definition,
        );
        let name = forms::line(draft.name.clone(), "", window, cx);
        cx.subscribe_in(&name, window, |form, _, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::Change) {
                form.suggest_id(window, cx);
            }
        })
        .detach();
        let model = models::menu(
            &snapshot,
            draft.model.as_ref(),
            "Not chosen yet",
            window,
            cx,
            |form: &mut Self, model, _, cx| {
                // An effort the new model does not offer goes.
                let snapshot = form.gateway.read(cx).snapshot.clone();
                let offered = model.as_ref().map(|model| model.efforts(&snapshot));
                form.draft.effort = form
                    .draft
                    .effort
                    .take()
                    .filter(|effort| offered.iter().flatten().any(|offered| offered == effort));
                form.draft.model = model;
            },
        );
        let helper = models::menu(
            &snapshot,
            None,
            "Add a model",
            window,
            cx,
            |form: &mut Self, model, window, cx| {
                if let Some(model) = model
                    && !form.draft.helper_models.contains(&model)
                {
                    form.draft.helper_models.push(model);
                }
                // The menu adds: it goes back to offering.
                let helper = form.helper.clone();
                window.defer(cx, move |window, cx| {
                    helper.update(cx, |menu, cx| menu.set_selected_value(&None, window, cx));
                });
            },
        );
        Self {
            page,
            part,
            digest,
            name,
            id: forms::line(draft.id.clone(), "", window, cx),
            suggested: draft.id.clone(),
            avatar: forms::line(
                draft.avatar.clone().unwrap_or_default(),
                "Initials",
                window,
                cx,
            ),
            role: forms::text(draft.role.clone(), 3, window, cx),
            personality: forms::text(draft.personality.clone().unwrap_or_default(), 4, window, cx),
            instructions: forms::text(draft.instructions.clone(), 8, window, cx),
            model,
            helper,
            agents: Fresh::default(),
            skills: Fresh::default(),
            peers: Fresh::default(),
            draft,
            gateway,
            saving: Saving::default(),
        }
    }

    fn suggest_id(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.digest.is_some() || forms::written(&self.id, cx) != self.suggested {
            return;
        }
        self.suggested = id_for(&forms::written(&self.name, cx));
        let id = self.suggested.clone();
        self.id
            .update(cx, |field, cx| field.set_value(id, window, cx));
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let gateway = self.gateway.clone();
        gateway::keep_fresh(
            self,
            &gateway,
            |form| &mut form.agents,
            |_| Command::Agents,
            gateway::agents,
            cx,
        );
        gateway::keep_fresh(
            self,
            &gateway,
            |form| &mut form.skills,
            |_| Command::Skills,
            |reply| match reply {
                Reply::Skills(skills) => Ok(skills),
                _ => Err(gateway::unexpected("the skills")),
            },
            cx,
        );
        gateway::keep_fresh(
            self,
            &gateway,
            |form| &mut form.peers,
            |_| Command::Peers,
            |reply| match reply {
                Reply::Peers(peers) => Ok(peers),
                _ => Err(gateway::unexpected("the paired gateways")),
            },
            cx,
        );
    }

    /// Change the choices made so far, from a control of this form.
    fn set(this: &WeakEntity<Self>, cx: &mut App, change: impl FnOnce(&mut AgentDraft)) {
        this.update(cx, |form, cx| {
            change(&mut form.draft);
            cx.notify();
        })
        .ok();
    }

    fn who(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.entity().downgrade();
        let function = {
            let this = this.clone();
            let options = Function::ALL.map(|f| (f, f.label().into())).to_vec();
            ui::choice(
                "Function",
                &self.draft.function,
                options,
                move |f, _, cx| {
                    Self::set(&this, cx, |draft| {
                        draft.function = f;
                        // Its own access stays within the new function's.
                        let ceiling = f.ceiling();
                        if let Some(own) = &mut draft.capabilities {
                            own.retain(|c| ceiling.contains(c));
                        }
                    });
                },
            )
        };
        let efforts = self
            .draft
            .model
            .as_ref()
            .map(|model| model.efforts(&self.gateway.read(cx).snapshot))
            .unwrap_or_default();
        let effort = (!efforts.is_empty() || self.draft.effort.is_some()).then(|| {
            let mut options = vec![(None, SharedString::from("Provider’s default"))];
            for effort in &efforts {
                let label = if effort == "none" {
                    "No reasoning".into()
                } else {
                    effort.clone().into()
                };
                options.push((Some(effort.clone()), label));
            }
            if let Some(kept) = &self.draft.effort
                && !efforts.contains(kept)
            {
                let label = format!("{kept} (not offered now)").into();
                options.push((Some(kept.clone()), label));
            }
            let this = this.clone();
            let choice = ui::choice(
                "Reasoning effort",
                &self.draft.effort,
                options,
                move |effort, _, cx| Self::set(&this, cx, |draft| draft.effort = effort),
            );
            forms::field("Reasoning effort", None, div().flex().child(choice), cx)
        });
        let creating = self.digest.is_none();
        forms::fields()
            .child(
                div()
                    .flex()
                    .gap_3()
                    .child(forms::line_field("Name", None, &self.name, cx).flex_1())
                    .when(creating, |row| {
                        let hint = "Lowercase letters, digits, - and _. It cannot change later.";
                        row.child(forms::line_field("ID", Some(hint), &self.id, cx).flex_1())
                    })
                    .child(
                        forms::line_field("Avatar", None, &self.avatar, cx)
                            .w(px(96.))
                            .flex_none(),
                    ),
            )
            .child(forms::text_field(
                "Role",
                Some("What it is responsible for, and what it is not"),
                &self.role,
                cx,
            ))
            .child(
                forms::field("Function", None, div().flex().child(function), cx)
                    .child(ui::small(self.draft.function.purpose(), cx)),
            )
            .child(
                div()
                    .flex()
                    .gap_3()
                    .child(
                        forms::field("Model", None, models::field("Model", &self.model), cx)
                            .flex_1(),
                    )
                    .children(effort),
            )
    }

    fn words(&self, cx: &App) -> Div {
        forms::fields()
            .child(forms::text_field(
                "Instructions",
                Some("How it works, every time"),
                &self.instructions,
                cx,
            ))
            .child(forms::text_field(
                "Personality",
                Some("Its voice and temperament"),
                &self.personality,
                cx,
            ))
    }

    fn access(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.entity().downgrade();
        let (function, own) = (self.draft.function, self.draft.capabilities.as_ref());
        let all = {
            let this = this.clone();
            ui::check(
                "Everything its function allows",
                own.is_none(),
                move |all, _, cx| {
                    let all = *all;
                    Self::set(&this, cx, |draft| {
                        draft.capabilities = (!all).then(|| draft.function.ceiling());
                    });
                },
            )
        };
        let most = own.map(|own| {
            let this = this.clone();
            ui::checks(
                "most",
                function.ceiling().into_iter().map(|c| (c, c.label())),
                own,
                move |capability, on, _, cx| {
                    Self::set(&this, cx, |draft| {
                        narrow(&mut draft.capabilities, capability, on);
                    });
                },
            )
        });
        // Starting subagents is on unless its own access leaves it out
        // (RUN-058); the rest is granted.
        let mut granted = self.draft.everywhere.clone();
        if own.is_none_or(|own| own.contains(&Capability::SpawnAgent)) {
            granted.insert(Capability::SpawnAgent);
        }
        let mut grantable = grantable_everywhere(function, own);
        grantable.insert(Capability::SpawnAgent);
        let everywhere = ui::checks(
            "everywhere",
            grantable.into_iter().map(|c| (c, c.label())),
            &granted,
            move |capability, on, _, cx| {
                Self::set(&this, cx, |draft| {
                    if capability != Capability::SpawnAgent {
                        capability.toggle_in(&mut draft.everywhere, on);
                        return;
                    }
                    if !on {
                        draft
                            .capabilities
                            .get_or_insert_with(|| draft.function.ceiling());
                    }
                    narrow(&mut draft.capabilities, capability, on);
                });
            },
        );
        forms::fields()
            .child(forms::field(
                "The most it may do",
                Some("Each project then grants it some of this."),
                div().flex().flex_col().gap_2().child(all).children(most),
                cx,
            ))
            .child(forms::field(
                "On every project",
                Some("These reach beyond a project, so they are granted once, here."),
                everywhere,
                cx,
            ))
    }

    fn team(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.entity().downgrade();
        let own = &self.draft.id;
        let agents = self.agents.value.iter().flat_map(|agents| &agents.agents);
        let agents: Vec<(String, SharedString)> = agents
            .filter(|agent| agent.id != *own)
            .map(|agent| (agent.id.clone(), agent.name.clone().into()))
            .collect();
        let skills: Vec<(String, SharedString)> = self
            .skills
            .value
            .iter()
            .flatten()
            .map(|skill| (skill.name.clone(), skill.name.clone().into()))
            .collect();
        let peers: Vec<(String, SharedString)> = self
            .peers
            .value
            .iter()
            .flatten()
            .map(|peer| (peer.name.clone(), peer.name.clone().into()))
            .collect();
        let several = |what: &'static str,
                       none: &'static str,
                       chosen: &[String],
                       mut options: Vec<(String, SharedString)>,
                       set: fn(&mut AgentDraft) -> &mut Vec<String>| {
            // What it names that is gone can still be taken off.
            for missing in chosen {
                if options.iter().all(|(id, _)| id != missing) {
                    let label = format!("{missing} (not listed now)").into();
                    options.push((missing.clone(), label));
                }
            }
            if options.is_empty() {
                return None;
            }
            let this = this.clone();
            let chosen = chosen.iter().cloned().collect();
            let menu = ui::several(what, none, &chosen, options, move |chosen, _, cx| {
                Self::set(&this, cx, |draft| {
                    let slot = set(draft);
                    *slot = in_order(slot, chosen);
                });
            });
            Some((what, menu))
        };
        let d = &self.draft;
        let groups = [
            several(
                "Hands tickets to",
                "No one",
                &d.routes,
                agents.clone(),
                |d| &mut d.routes,
            ),
            several("Reviewed by", "No one", &d.reviewers, agents, |d| {
                &mut d.reviewers
            }),
            several("Skills", "None", &d.skills, skills, |d| &mut d.skills),
            several(
                "Takes tickets from gateways",
                "None",
                &d.accepts_from,
                peers,
                |d| &mut d.accepts_from,
            ),
        ];
        let at_once = {
            let this = this.clone();
            let options = (1..=MAX_ACTIVE)
                .map(|n| (n, n.to_string().into()))
                .collect();
            ui::choice(
                "Tickets at once",
                &d.max_active,
                options,
                move |n, _, cx| {
                    Self::set(&this, cx, |draft| draft.max_active = n);
                },
            )
        };
        let mut controls: Vec<(&'static str, AnyElement)> = groups.into_iter().flatten().collect();
        controls.push(("Tickets at once", at_once));
        let failure = self.agents.failure.as_ref();
        forms::fields()
            .children(failure.map(|report| ui::problem("Other agents were not read", report, cx)))
            .child(forms::beside(controls, cx))
            .child(forms::field(
                "Models for its subagents",
                None,
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children((!d.helper_models.is_empty()).then(|| self.helpers(cx)))
                    .child(models::field("Models for its subagents", &self.helper)),
                cx,
            ))
    }

    /// The models its helpers may use, each with a way to take it out.
    fn helpers(&self, cx: &mut Context<Self>) -> Div {
        let mut chips = div().flex().flex_wrap().gap_1p5();
        for model in &self.draft.helper_models {
            let gone = model.clone();
            chips = chips.child(
                div()
                    .flex()
                    .items_center()
                    .child(ui::chip(model.to_string(), Tone::Info, cx))
                    .child(
                        KitButton::new(SharedString::from(format!("helper-{model}")))
                            .ghost()
                            .xsmall()
                            .icon(KitIcon::Close)
                            .accessibility_label(format!("Remove {model}"))
                            .on_click(cx.listener(move |form, _, _, cx| {
                                form.draft.helper_models.retain(|model| *model != gone);
                                cx.notify();
                            })),
                    ),
            );
        }
        chips
    }
}

impl Form for AgentForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        forms::lacking([
            (!forms::written(&self.name, cx).is_empty(), "a name"),
            (valid_id(&forms::written(&self.id, cx)), "an ID"),
            (!forms::written_text(&self.role, cx).is_empty(), "a role"),
        ])
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let some = |text: String| (!text.is_empty()).then_some(text);
        let mut draft = self.draft.clone();
        draft.id = forms::written(&self.id, cx);
        draft.name = forms::written(&self.name, cx);
        draft.avatar = some(forms::written(&self.avatar, cx));
        draft.role = forms::written_text(&self.role, cx);
        draft.personality = some(forms::written_text(&self.personality, cx));
        draft.instructions = forms::written_text(&self.instructions, cx);
        // Only what its function and own access still allow is granted.
        let grantable = grantable_everywhere(draft.function, draft.capabilities.as_ref());
        draft.everywhere.retain(|c| grantable.contains(c));
        if draft.model.is_none() {
            // An effort is for a model.
            draft.effort = None;
        }
        let id = draft.id.clone();
        let command = Command::SaveAgent {
            draft,
            expected_digest: self.digest.clone(),
        };
        let gateway = self.gateway.clone();
        forms::save(
            self,
            &gateway,
            "Saving the agent",
            command,
            window,
            cx,
            move |form, _, cx| {
                form.page
                    .update(cx, |page, cx| {
                        page.show(Shown::Agent(id), cx);
                        page.reread(cx);
                    })
                    .ok();
            },
        );
    }
}

impl Render for AgentForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh(cx);
        let this = cx.entity().downgrade();
        let parts = ui::segmented(
            "agent-part",
            self.part,
            &[
                (Part::Who, "Who it is"),
                (Part::Words, "Instructions"),
                (Part::Access, "Access"),
                (Part::Team, "Team & models"),
            ],
            move |part, _, cx| {
                this.update(cx, |form, cx| {
                    form.part = part;
                    cx.notify();
                })
                .ok();
            },
            cx,
        );
        let part = match self.part {
            Part::Who => self.who(cx),
            Part::Words => self.words(cx),
            Part::Access => self.access(cx),
            Part::Team => self.team(cx),
        };
        let verb = if self.digest.is_some() {
            "Save"
        } else {
            "Create agent"
        };
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(parts)
            .child(part.min_h(px(330.)))
            .child(forms::footer(self, verb, cx))
    }
}
