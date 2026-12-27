//! Starting a helper of a conversation, or a team of them: what it works as,
//! its model, what it may use, and its task.
use crate::chat::composer::{TEXT_ATTACHMENT_LIMIT, model_label};
use crate::forms::{self, Form, Saving};
use crate::gateway::{self, Crew, Fresh};
use crate::models::field::ModelField;
use crate::pages::Shell;
use crate::ui::{self, Colors};
use a206_core::teams::TeamRole;
use a206_core::{
    AgentProfile, AgentSummary, AgentTeam, Agents, Capability, Command, Id, Mode, ModelKey, Reply,
    Snapshot, Thread, helpers,
};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Entity, SharedString, Window};
use std::collections::{BTreeSet, VecDeque};

pub fn open(shell: &Shell, of: Id, window: &mut Window, cx: &mut App) {
    let snapshot = shell.gateway.read(cx).snapshot.clone();
    let Some(thread) = snapshot.thread(of) else {
        return;
    };
    let shell = shell.clone();
    let form = cx.new(|cx| Start::new(shell, thread, &snapshot, window, cx));
    forms::open("Start a helper", 640., form, window, cx);
}

/// What a helper works as.
#[derive(Clone, PartialEq)]
enum As {
    /// Nothing in particular.
    Plain,
    Profile(String),
    /// The coordinator of this team.
    Team(String),
    /// The agent whose conversation this is, or one it hands tickets to.
    Agent(Option<String>),
}

struct Start {
    shell: Shell,
    of: Id,
    works_as: As,
    /// Its mode, where nothing else says it.
    mode: Mode,
    /// Its model, where nothing else says it.
    model: ModelField,
    /// What it may use, once the user changed that.
    may: Option<BTreeSet<Capability>>,
    title: Entity<InputState>,
    task: Entity<TextareaState>,
    crew: Fresh<Crew>,
    agents: Fresh<Agents>,
    saving: Saving,
}

impl Start {
    fn new(
        shell: Shell,
        thread: &Thread,
        snapshot: &Snapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let allowed = &thread.subagent_models;
        let own = thread.model.clone();
        let model = own
            .filter(|own| allowed.is_empty() || allowed.contains(own))
            .or_else(|| allowed.first().cloned());
        let agent = helpers::carrier(snapshot, thread.id).is_some();
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        Self {
            model: ModelField::new(&shell.gateway, model, None, |f| &mut f.model, window, cx),
            of: thread.id,
            works_as: if agent { As::Agent(None) } else { As::Plain },
            mode: if thread.mode.agent_only() {
                Mode::Plan
            } else {
                thread.mode
            },
            may: None,
            title: forms::line("", "", window, cx),
            task: forms::text("", 5, window, cx),
            crew: Fresh::default(),
            agents: Fresh::default(),
            saving: Saving::default(),
            shell,
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let gateway = self.shell.gateway.clone();
        gateway::keep_fresh(
            self,
            &gateway,
            |form| &mut form.agents,
            |_| Command::Agents,
            gateway::agents,
            cx,
        );
        gateway::keep_fresh_by(
            self,
            &gateway,
            |form| &mut form.crew,
            |_, line| gateway::crew(line),
            cx,
        );
    }

    /// What it can work as.
    fn choices(&self, thread: &Thread, snapshot: &Snapshot) -> Vec<(As, SharedString)> {
        if let Some(agent) = helpers::carrier(snapshot, thread.id) {
            let own = format!("{} (this agent)", agent.name);
            let agents = self.agents.value.as_ref();
            let carrying = agents.and_then(|agents| agents.get(&agent.id));
            let routes = carrying.map_or(&[][..], |agent| &agent.routes);
            let others = routes.iter().map(|id| {
                let name = gateway::agent_name(id, agents);
                (As::Agent(Some(id.clone())), name)
            });
            return std::iter::once((As::Agent(None), own.into()))
                .chain(others)
                .collect();
        }
        // A team's coordinator starts only its members.
        let coordinates = |team: &&a206_core::ThreadTeam| team.role == TeamRole::Coordinator;
        let own_team = thread.team.as_deref().filter(coordinates);
        let is_offered = |id: &str| own_team.is_none_or(|team| team.has_member(id));
        let mut choices = Vec::new();
        if own_team.is_none() {
            choices.push((As::Plain, "No profile".into()));
        }
        let Some((profiles, teams)) = &self.crew.value else {
            return choices;
        };
        let offered = profiles.profiles.iter().filter(|p| is_offered(&p.id));
        choices.extend(offered.map(|p| (As::Profile(p.id.clone()), p.name.clone().into())));
        if thread.team.is_none() {
            let named = |team: &AgentTeam| {
                let label = format!("Team: {}", team.name);
                (As::Team(team.id.clone()), label.into())
            };
            choices.extend(teams.teams.iter().map(named));
        }
        choices
    }

    fn team(&self) -> Option<&AgentTeam> {
        let As::Team(id) = &self.works_as else {
            return None;
        };
        self.crew.value.as_ref()?.1.get(id)
    }

    /// The profile it starts from: a team's is its coordinator's.
    fn profile(&self) -> Option<&AgentProfile> {
        let id = match &self.works_as {
            As::Plain | As::Agent(_) => return None,
            As::Profile(id) => id,
            As::Team(_) => &self.team()?.coordinator,
        };
        self.crew.value.as_ref()?.0.get(id)
    }

    /// Whether the profile or the team it starts from is there.
    fn is_known(&self) -> bool {
        matches!(self.works_as, As::Plain | As::Agent(_)) || self.profile().is_some()
    }

    fn mode(&self, thread: &Thread) -> Mode {
        match &self.works_as {
            As::Agent(other) => {
                let agents = self.agents.value.as_ref();
                let other = other.as_ref().zip(agents);
                let other = other.and_then(|(id, agents)| agents.get(id));
                other.map_or(thread.mode, |agent| agent.function.mode())
            }
            _ => self.profile().and_then(|p| p.mode).unwrap_or(self.mode),
        }
    }

    /// The model of a helper from `profile`, if that names one.
    fn named(profile: &AgentProfile, thread: &Thread, snapshot: &Snapshot) -> Option<ModelKey> {
        profile.model.as_ref()?;
        helpers::model_of(
            profile,
            &thread.subagent_models,
            snapshot.models().map(|model| &model.key),
            &snapshot.settings.providers,
        )
    }

    /// Whether the profile says which model it uses.
    fn names_a_model(&self) -> bool {
        self.profile().is_some_and(|p| p.model.is_some())
    }

    fn model(&self, thread: &Thread, snapshot: &Snapshot) -> Option<ModelKey> {
        match self.profile() {
            Some(profile) if profile.model.is_some() => Self::named(profile, thread, snapshot),
            _ => self.model.model.clone(),
        }
    }

    /// The profiles of its members, for a team.
    fn members(&self) -> impl Iterator<Item = &AgentProfile> {
        let team = self.team().zip(self.crew.value.as_ref());
        team.into_iter()
            .flat_map(|(team, (profiles, _))| team.members.iter().map(|id| profiles.get(id)))
            .flatten()
    }

    /// The models that helpers of the conversation have to be allowed for it:
    /// its own and, for a team, those its members name.
    fn uses(&self, thread: &Thread, snapshot: &Snapshot) -> BTreeSet<ModelKey> {
        let members = self.members();
        let members = members.filter_map(|profile| Self::named(profile, thread, snapshot));
        let own = self.model(thread, snapshot).into_iter();
        own.chain(members).collect()
    }

    /// Those of a team that could not start: among the models then allowed,
    /// not exactly one is what the profile names, so the gateway refuses.
    /// Without its coordinator nothing starts; the others are asked for later.
    fn stuck(&self, thread: &Thread, snapshot: &Snapshot) -> Vec<&AgentProfile> {
        let allowed = &thread.subagent_models | &self.uses(thread, snapshot);
        let providers = &snapshot.settings.providers;
        let starts = |profile: &AgentProfile| {
            let model = helpers::model_of(profile, &allowed, [], providers);
            profile.model.is_none() || model.is_some()
        };
        let coordinator = self.team().and_then(|_| self.profile());
        let all = coordinator.into_iter().chain(self.members());
        all.filter(|profile| !starts(profile)).collect()
    }

    /// The most that what it works as may hold.
    fn ceiling(&self, thread: &Thread, snapshot: &Snapshot) -> BTreeSet<Capability> {
        let own = helpers::carrier(snapshot, thread.id).map(|agent| &agent.id);
        let id = match &self.works_as {
            As::Agent(other) => other.as_ref().or(own),
            _ => None,
        };
        let agent = id.zip(self.agents.value.as_ref());
        agent
            .and_then(|(id, agents)| agents.get(id))
            .map_or_else(|| self.mode(thread).ceiling(), AgentSummary::ceiling)
    }

    /// What it can be given: no more than the conversation has.
    fn offered(&self, thread: &Thread, snapshot: &Snapshot) -> BTreeSet<Capability> {
        let mut offered = &helpers::holds(snapshot, thread.id) & &self.ceiling(thread, snapshot);
        if let Some(most) = self.profile().and_then(|p| p.capabilities.as_ref()) {
            offered = &offered & most;
        }
        offered
    }

    /// What it is given: at first, what a new conversation in its mode has. A
    /// team's coordinator gets all of it, to pass on.
    fn given(&self, thread: &Thread, snapshot: &Snapshot) -> BTreeSet<Capability> {
        let offered = self.offered(thread, snapshot);
        let given = match (&self.may, &self.works_as) {
            (Some(may), _) => may.clone(),
            (None, As::Team(_)) => return offered,
            (None, _) => {
                let settings = &snapshot.settings;
                settings.default_capabilities_for(self.mode(thread))
            }
        };
        &given & &offered
    }

    /// What starts it, if nothing lacks.
    fn command(&self, thread: &Thread, snapshot: &Snapshot, cx: &App) -> Option<Command> {
        let (parent, title) = (self.of, forms::written(&self.title, cx));
        let requested = self.given(thread, snapshot);
        let (mode, model) = (self.mode(thread), self.model(thread, snapshot)?);
        Some(match &self.works_as {
            As::Agent(borrow) => Command::CreateHelper {
                parent,
                title,
                model,
                requested,
                borrow: borrow.clone(),
            },
            As::Plain => Command::CreateSubagent {
                parent,
                title,
                mode,
                model,
                requested,
            },
            As::Profile(profile) => Command::CreateProfileSubagent {
                parent,
                title,
                mode,
                model,
                requested,
                profile: profile.clone(),
            },
            As::Team(team) => Command::StartTeam {
                parent,
                team: team.clone(),
                title,
                mode,
                model,
                requested,
            },
        })
    }

    /// Send the first of `commands`, then the rest; the last one makes the
    /// conversation, which opens with its task sent.
    fn run(&mut self, mut commands: VecDeque<Command>, window: &Window, cx: &mut Context<Self>) {
        let Some(command) = commands.pop_front() else {
            return;
        };
        let gateway = self.shell.gateway.clone();
        gateway::change(
            &gateway,
            "Starting the helper",
            command,
            window,
            cx,
            move |form, result, window, cx| match result {
                Ok(Reply::Thread(helper)) => {
                    window.close_all_dialogs(cx);
                    let task = forms::written_text(&form.task, cx);
                    form.shell.say(helper.id, task, window, cx);
                }
                Ok(_) => form.run(commands, window, cx),
                Err(report) => {
                    form.saving.busy = false;
                    form.saving.failure = Some(report);
                }
            },
        );
    }

    fn set(form: &gpui_kit::WeakEntity<Self>, cx: &mut App, change: impl FnOnce(&mut Self)) {
        form.update(cx, |form, cx| {
            change(form);
            cx.notify();
        })
        .ok();
    }

    fn model_field(
        &self,
        thread: &Thread,
        snapshot: &Snapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !self.names_a_model() {
            return self.model.fields(cx).into_any_element();
        }
        let model = self.model(thread, snapshot).map_or_else(
            || "Its profile names a model that not exactly one provider has".to_owned(),
            |key| model_label(&key, snapshot),
        );
        ui::fact("Model", model, cx).into_any_element()
    }
}

impl Form for Start {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn refused(&self) -> &'static str {
        "Not started"
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        let snapshot = &self.shell.gateway.read(cx).snapshot;
        let thread = snapshot.thread(self.of);
        let model = thread.is_some_and(|thread| self.model(thread, snapshot).is_some());
        let settled = self.names_a_model() || self.model.settled(cx);
        let stuck = thread.map(|thread| self.stuck(thread, snapshot));
        let mut stuck = stuck.into_iter().flatten();
        let leads = self.profile().map(|profile| &profile.id);
        let led = !stuck.any(|profile| Some(&profile.id) == leads);
        let task = forms::written_text(&self.task, cx);
        forms::lacking([
            (!forms::written(&self.title, cx).is_empty(), "a title"),
            (task.len() <= TEXT_ATTACHMENT_LIMIT, "a shorter task"),
            (self.is_known(), "its profile"),
            (model && settled, "a model"),
            (led, "a model for its coordinator"),
        ])
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let snapshot = self.shell.gateway.read(cx).snapshot.clone();
        let Some(thread) = snapshot.thread(self.of) else {
            return;
        };
        let Some(start) = self.command(thread, &snapshot, cx) else {
            return;
        };
        if std::mem::replace(&mut self.saving.busy, true) {
            return;
        }
        self.saving.failure = None;
        let uses = self.uses(thread, &snapshot).into_iter();
        let mut commands: VecDeque<Command> = uses
            .filter(|model| !thread.subagent_models.contains(model))
            .map(|model| Command::SetSubagentModel {
                id: self.of,
                model,
                allowed: true,
            })
            .collect();
        commands.push_back(start);
        self.run(commands, window, cx);
        cx.notify();
    }
}

impl Render for Start {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh(cx);
        let snapshot = self.shell.gateway.read(cx).snapshot.clone();
        let Some(thread) = snapshot.thread(self.of) else {
            return ui::muted("This conversation is gone.", cx).into_any_element();
        };
        let this = cx.entity().downgrade();
        let choices = self.choices(thread, &snapshot);
        let works_as = (choices.len() > 1 || choices.iter().all(|(of, _)| *of != self.works_as))
            .then(|| {
                let this = this.clone();
                let menu = ui::choice("Works as", &self.works_as, choices, move |of, _, cx| {
                    Self::set(&this, cx, |form| {
                        form.works_as = of;
                        form.may = None;
                    });
                });
                ("Works as", menu.into_any_element())
            });
        let chooses_mode = match &self.works_as {
            As::Agent(_) => false,
            _ => self.profile().is_none_or(|profile| profile.mode.is_none()),
        };
        let mode = chooses_mode.then(|| {
            let this = this.clone();
            let modes = Mode::ALL.map(|mode| (mode, mode.label().into())).into();
            let menu = ui::choice("Mode", &self.mode, modes, move |mode, _, cx| {
                Self::set(&this, cx, |form| {
                    form.mode = mode;
                    form.may = None;
                });
            });
            ("Mode", menu.into_any_element())
        });
        let kind: Vec<_> = works_as.into_iter().chain(mode).collect();
        let kind = (!kind.is_empty()).then(|| forms::beside(kind, cx));
        let offered = self.offered(thread, &snapshot);
        let may = if offered.is_empty() {
            ui::small("Nothing: this conversation has nothing to pass on", cx).into_any_element()
        } else {
            let given = self.given(thread, &snapshot);
            let options = offered.into_iter().map(|c| (c, c.label()));
            let all = given.clone();
            ui::checks("May use", options, &given, move |capability, on, _, cx| {
                let mut may = all.clone();
                capability.toggle_in(&mut may, on);
                Self::set(&this, cx, |form| form.may = Some(may));
            })
        };
        // A team's members bring models that the form does not choose.
        let allows = if self.team().is_some() {
            let uses = self.uses(thread, &snapshot);
            let names: Vec<_> = uses.iter().map(|key| model_label(key, &snapshot)).collect();
            let names = names.join(", ");
            format!("This conversation’s helpers may use from then on: {names}")
        } else {
            "This conversation’s helpers may use it from then on".to_owned()
        };
        let stuck = self.stuck(thread, &snapshot).into_iter().map(|profile| {
            let model = profile.model.as_deref().unwrap_or_default();
            let words = format!(
                "{} could not start: not exactly one provider has {model}. Name one in its profile.",
                profile.name
            );
            let label = format!("stuck:{}", profile.name);
            ui::marked(label, ui::small(words, cx).text_color(Colors::of(cx).danger_text))
        });
        let stuck: Vec<_> = stuck.collect();
        let reading = self.crew.failure.as_ref().or(self.agents.failure.as_ref());
        let reading = reading
            .cloned()
            .map(|report| ui::problem("Profiles and agents could not be read", &report, cx));
        forms::fields()
            .children(reading)
            .child(forms::line_field("Title", None, &self.title, cx))
            .child(forms::text_field(
                "Task",
                Some("Its first message"),
                &self.task,
                cx,
            ))
            .children(kind)
            .child(self.model_field(thread, &snapshot, cx))
            .child(ui::small(allows, cx))
            .children(stuck)
            .child(forms::field("May use", None, may, cx))
            .child(forms::footer(self, "Start", cx))
            .into_any_element()
    }
}
