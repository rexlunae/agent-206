//! Helper profiles, which a conversation can delegate to, and teams of
//! them: how each is set up, and the forms that make and edit them.
use super::{AgentsPage, Shown, in_order};
use crate::forms::{self, Form, Saving};
use crate::gateway::Gateway;
use crate::models::{self, Models};
use crate::ui::{self, Tone};
use a206_core::profiles::{id_for, valid_id};
use a206_core::teams::MAX_MEMBERS;
use a206_core::{
    AgentModel, AgentProfile, AgentProfileDraft, AgentProfiles, AgentTeam, AgentTeamDraft,
    Capability, Command, Mode,
};
use future_css_gpui::IconName;
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::component::text::TextView;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Div, Entity, SharedString, WeakEntity, Window, div};
use std::collections::BTreeSet;

/// The model a profile names, as an agent would name it.
fn model(profile: &AgentProfile) -> Option<AgentModel> {
    profile.model.clone().map(|model| AgentModel {
        model,
        connection: profile.connection.clone(),
    })
}

/// A profile or team that is listed no more, or not read yet.
fn missing(page: &AgentsPage, id: &str, icon: IconName, cx: &App) -> AnyElement {
    let words = match &page.crew.value {
        Some(_) => format!("{id} is gone."),
        None => "Reading…".to_owned(),
    };
    ui::page(
        "crew-page",
        icon,
        id.to_owned(),
        div(),
        ui::muted(words, cx),
        cx,
    )
    .into_any_element()
}

fn page_of(
    page: &AgentsPage,
    icon: IconName,
    name: &str,
    body: impl IntoElement,
    edit: fn(&AgentsPage, &mut Window, &mut Context<AgentsPage>),
    cx: &mut Context<AgentsPage>,
) -> AnyElement {
    let ready = page.shell.gateway.read(cx).ready();
    let edit = ui::button(
        "crew",
        "Edit",
        ButtonVariant::Secondary,
        ready,
        cx.listener(move |page, _, window, cx| {
            page.with_crew(window, cx, move |page, window, cx| edit(page, window, cx));
        }),
    );
    ui::page("crew-page", icon, name.to_owned(), edit, body, cx).into_any_element()
}

fn instructions(title: &'static str, text: &str, cx: &App) -> Option<Div> {
    let text = text.trim();
    (!text.is_empty()).then(|| {
        let text = TextView::markdown("crew-instructions", text.to_owned()).selectable(true);
        ui::card(title, div().text_sm().child(text), cx)
    })
}

/// The profile `id`, as the page shows it.
pub fn profile(page: &AgentsPage, id: &str, cx: &mut Context<AgentsPage>) -> AnyElement {
    let crew = page.crew.value.as_ref();
    let Some(profile) = crew.and_then(|(profiles, _)| profiles.get(id)) else {
        return missing(page, id, IconName::File, cx);
    };
    let may = match &profile.capabilities {
        None => div().child("Whatever the conversation that starts it passes on"),
        Some(set) if set.is_empty() => div().child("Nothing"),
        Some(set) => ui::chips(set.iter().map(|c| c.label().into()), Tone::Info, cx),
    };
    let facts = div()
        .flex()
        .flex_col()
        .gap_3()
        .child(ui::fact(
            "Mode",
            profile.mode.map_or("Any", Mode::label),
            cx,
        ))
        .child(ui::fact(
            "Model",
            model(profile).map_or_else(
                || "Any the conversation allows its subagents".to_owned(),
                |model| model.to_string(),
            ),
            cx,
        ))
        .child(ui::fact("The most it may do", may, cx));
    let description = profile.description.clone();
    let body = div()
        .flex()
        .flex_col()
        .gap_4()
        .child(ui::muted(
            description.unwrap_or_else(|| "A preset for subagents.".to_owned()),
            cx,
        ))
        .child(ui::card("Helper profile", facts, cx))
        .children(instructions("Instructions", &profile.instructions, cx));
    let edit = |page: &AgentsPage, window: &mut Window, cx: &mut Context<AgentsPage>| {
        let Some(Shown::Profile(id)) = &page.shown else {
            return;
        };
        let crew = page.crew.value.as_ref();
        if let Some(profile) = crew.and_then(|(profiles, _)| profiles.get(id)) {
            open_profile(page, Some(profile.clone()), window, cx);
        }
    };
    page_of(page, IconName::File, &profile.name, body, edit, cx)
}

/// The team `id`, as the page shows it.
pub fn team(page: &AgentsPage, id: &str, cx: &mut Context<AgentsPage>) -> AnyElement {
    let crew = page.crew.value.as_ref();
    let Some((profiles, team)) =
        crew.and_then(|(profiles, teams)| Some((profiles, teams.get(id)?)))
    else {
        return missing(page, id, IconName::GitBranch, cx);
    };
    let name = |id: &str| -> SharedString {
        profiles.get(id).map_or_else(
            || format!("{id} (gone)").into(),
            |profile| profile.name.clone().into(),
        )
    };
    let members = team.members.iter().map(|id| name(id));
    let facts = div()
        .flex()
        .flex_col()
        .gap_3()
        .child(ui::fact("Coordinator", name(&team.coordinator), cx))
        .child(ui::fact(
            "Members it hands tasks to",
            ui::chips(members, Tone::Info, cx),
            cx,
        ));
    let body = div()
        .flex()
        .flex_col()
        .gap_4()
        .children(team.description.clone().map(|words| ui::muted(words, cx)))
        .child(ui::card("Team", facts, cx))
        .children(instructions("Shared instructions", &team.instructions, cx));
    let edit = |page: &AgentsPage, window: &mut Window, cx: &mut Context<AgentsPage>| {
        let Some(Shown::Team(id)) = &page.shown else {
            return;
        };
        let crew = page.crew.value.as_ref();
        if let Some(team) = crew.and_then(|(_, teams)| teams.get(id)) {
            open_team(page, Some(team.clone()), window, cx);
        }
    };
    page_of(page, IconName::GitBranch, &team.name, body, edit, cx)
}

/// What profiles and teams both have: a name, the ID that follows it until
/// the user writes another, a description and instructions.
struct Identity {
    /// Whether it is new, so its ID can still be chosen.
    new: bool,
    name: Entity<InputState>,
    id: Entity<InputState>,
    suggested: String,
    description: Entity<InputState>,
    instructions: Entity<TextareaState>,
}

/// A form with an [`Identity`].
trait Named: Form {
    fn identity(&mut self) -> &mut Identity;
}

impl Identity {
    fn new<F: Named>(
        id: Option<&str>,
        name: &str,
        description: Option<&str>,
        instructions: &str,
        window: &mut Window,
        cx: &mut Context<F>,
    ) -> Self {
        let field = forms::line(name.to_owned(), "", window, cx);
        cx.subscribe_in(&field, window, |form, _, event: &InputEvent, window, cx| {
            if !matches!(event, InputEvent::Change) {
                return;
            }
            let identity = form.identity();
            if !identity.new || forms::written(&identity.id, cx) != identity.suggested {
                return;
            }
            identity.suggested = id_for(&forms::written(&identity.name, cx));
            let suggested = identity.suggested.clone();
            let field = identity.id.clone();
            field.update(cx, |field, cx| field.set_value(suggested, window, cx));
        })
        .detach();
        let described = description.unwrap_or_default().to_owned();
        Self {
            new: id.is_none(),
            name: field,
            id: forms::line(id.unwrap_or_default().to_owned(), "", window, cx),
            suggested: String::new(),
            description: forms::line(described, "", window, cx),
            instructions: forms::text(instructions.to_owned(), 5, window, cx),
        }
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        forms::lacking([
            (!forms::written(&self.name, cx).is_empty(), "a name"),
            (valid_id(&forms::written(&self.id, cx)), "an ID"),
        ])
    }

    fn description(&self, cx: &App) -> Option<String> {
        let words = forms::written(&self.description, cx);
        (!words.is_empty()).then_some(words)
    }

    fn fields(&self, cx: &App) -> Div {
        forms::fields()
            .child(
                div()
                    .flex()
                    .gap_3()
                    .child(forms::line_field("Name", None, &self.name, cx).flex_1())
                    .when(self.new, |row| {
                        let hint = "Lowercase letters, digits, - and _. It cannot change later.";
                        row.child(forms::line_field("ID", Some(hint), &self.id, cx).flex_1())
                    }),
            )
            .child(forms::line_field(
                "Description",
                None,
                &self.description,
                cx,
            ))
    }
}

/// Show `form`'s dialog with the cursor in its name.
fn show<F: Named>(
    heading: &'static str,
    form: Entity<F>,
    window: &mut Window,
    cx: &mut Context<AgentsPage>,
) {
    let name = form.update(cx, |form, _| form.identity().name.clone());
    forms::open(heading, 600., form, window, cx);
    name.update(cx, |name, cx| name.focus(window, cx));
}

pub fn open_profile(
    page: &AgentsPage,
    profile: Option<AgentProfile>,
    window: &mut Window,
    cx: &mut Context<AgentsPage>,
) {
    let gateway = page.shell.gateway.clone();
    let owner = cx.entity().downgrade();
    let heading = if profile.is_some() {
        "Edit helper profile"
    } else {
        "New helper profile"
    };
    let form = cx.new(|cx| {
        let snapshot = gateway.read(cx).snapshot.clone();
        let of = profile.as_ref();
        let chosen = of.and_then(model);
        let menu = models::menu(
            &snapshot,
            chosen.as_ref(),
            "Any the conversation allows",
            window,
            cx,
            |form: &mut ProfileForm, model, _, _| form.model = model,
        );
        ProfileForm {
            identity: Identity::new(
                of.map(|p| p.id.as_str()),
                of.map(|p| p.name.as_str()).unwrap_or_default(),
                of.and_then(|p| p.description.as_deref()),
                of.map(|p| p.instructions.as_str()).unwrap_or_default(),
                window,
                cx,
            ),
            mode: of.and_then(|p| p.mode),
            model: chosen,
            capabilities: of.and_then(|p| p.capabilities.clone()),
            digest: profile.map(|profile| profile.digest),
            menu,
            gateway,
            page: owner,
            saving: Saving::default(),
        }
    });
    show(heading, form, window, cx);
}

struct ProfileForm {
    gateway: Entity<Gateway>,
    page: WeakEntity<AgentsPage>,
    /// The version edited, which the save must still find.
    digest: Option<String>,
    identity: Identity,
    mode: Option<Mode>,
    model: Option<AgentModel>,
    menu: Models,
    capabilities: Option<BTreeSet<Capability>>,
    saving: Saving,
}

impl Named for ProfileForm {
    fn identity(&mut self) -> &mut Identity {
        &mut self.identity
    }
}

/// Send `command`, then show what it saved.
fn save<F: Form>(
    form: &mut F,
    gateway: &Entity<Gateway>,
    page: WeakEntity<AgentsPage>,
    command: Command,
    shown: Shown,
    window: &Window,
    cx: &mut Context<F>,
) {
    let doing = match shown {
        Shown::Team(_) => "Saving the team",
        _ => "Saving the profile",
    };
    forms::save(
        form,
        gateway,
        doing,
        command,
        window,
        cx,
        move |_, _, cx| {
            page.update(cx, |page, cx| {
                page.show(shown, cx);
                page.reread(cx);
            })
            .ok();
        },
    );
}

impl Form for ProfileForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        self.identity.needs(cx)
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = forms::written(&self.identity.id, cx);
        let model = self.model.clone();
        let command = Command::SaveAgentProfile {
            draft: AgentProfileDraft {
                id: id.clone(),
                name: forms::written(&self.identity.name, cx),
                description: self.identity.description(cx),
                mode: self.mode,
                connection: model.as_ref().and_then(|model| model.connection.clone()),
                model: model.map(|model| model.model),
                capabilities: self.capabilities.clone(),
                instructions: forms::written_text(&self.identity.instructions, cx),
            },
            expected_digest: self.digest.clone(),
        };
        let (gateway, page) = (self.gateway.clone(), self.page.clone());
        save(
            self,
            &gateway,
            page,
            command,
            Shown::Profile(id),
            window,
            cx,
        );
    }
}

impl Render for ProfileForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let mode = {
            let this = this.clone();
            let options = std::iter::once((None, "Any".into()))
                .chain(Mode::ALL.into_iter().map(|m| (Some(m), m.label().into())))
                .collect();
            ui::choice("Mode", &self.mode, options, move |mode, _, cx| {
                this.update(cx, |form, cx| {
                    form.mode = mode;
                    cx.notify();
                })
                .ok();
            })
        };
        let every =
            || -> BTreeSet<Capability> { Mode::ALL.into_iter().flat_map(Mode::ceiling).collect() };
        let all = {
            let this = this.clone();
            ui::check(
                "Whatever the conversation passes on",
                self.capabilities.is_none(),
                move |all, _, cx| {
                    let all = *all;
                    this.update(cx, |form, cx| {
                        form.capabilities = (!all).then(BTreeSet::new);
                        cx.notify();
                    })
                    .ok();
                },
            )
        };
        let limits = self.capabilities.as_ref().map(|chosen| {
            ui::checks(
                "most",
                every().into_iter().map(|c| (c, c.label())),
                chosen,
                move |capability, on, _, cx| {
                    this.update(cx, |form, cx| {
                        if let Some(set) = &mut form.capabilities {
                            capability.toggle_in(set, on);
                        }
                        cx.notify();
                    })
                    .ok();
                },
            )
        });
        let verb = if self.digest.is_some() {
            "Save"
        } else {
            "Create profile"
        };
        self.identity
            .fields(cx)
            .child(
                div()
                    .flex()
                    .gap_3()
                    .child(
                        forms::field("Model", None, models::field("Model", &self.menu), cx)
                            .flex_1(),
                    )
                    .child(forms::field("Mode", None, div().flex().child(mode), cx)),
            )
            .child(forms::field(
                "The most it may do",
                None,
                div().flex().flex_col().gap_2().child(all).children(limits),
                cx,
            ))
            .child(forms::text_field(
                "Instructions",
                None,
                &self.identity.instructions,
                cx,
            ))
            .child(forms::footer(self, verb, cx))
    }
}

pub fn open_team(
    page: &AgentsPage,
    team: Option<AgentTeam>,
    window: &mut Window,
    cx: &mut Context<AgentsPage>,
) {
    let gateway = page.shell.gateway.clone();
    let owner = cx.entity().downgrade();
    let profiles = page
        .crew
        .value
        .as_ref()
        .map(|(profiles, _)| profiles.clone())
        .unwrap_or_default();
    let heading = if team.is_some() {
        "Edit team"
    } else {
        "New team"
    };
    let form = cx.new(|cx| {
        let of = team.as_ref();
        TeamForm {
            identity: Identity::new(
                of.map(|t| t.id.as_str()),
                of.map(|t| t.name.as_str()).unwrap_or_default(),
                of.and_then(|t| t.description.as_deref()),
                of.map(|t| t.instructions.as_str()).unwrap_or_default(),
                window,
                cx,
            ),
            coordinator: of.map(|t| t.coordinator.clone()),
            members: of.map(|t| t.members.clone()).unwrap_or_default(),
            digest: team.map(|team| team.digest),
            profiles,
            gateway,
            page: owner,
            saving: Saving::default(),
        }
    });
    show(heading, form, window, cx);
}

struct TeamForm {
    gateway: Entity<Gateway>,
    page: WeakEntity<AgentsPage>,
    /// The version edited, which the save must still find.
    digest: Option<String>,
    identity: Identity,
    profiles: AgentProfiles,
    coordinator: Option<String>,
    members: Vec<String>,
    saving: Saving,
}

impl Named for TeamForm {
    fn identity(&mut self) -> &mut Identity {
        &mut self.identity
    }
}

impl TeamForm {
    /// Every profile by name, and what `chosen` names that is gone.
    fn options(&self, chosen: &[String]) -> Vec<(String, SharedString)> {
        let mut options: Vec<(String, SharedString)> = self
            .profiles
            .profiles
            .iter()
            .map(|profile| (profile.id.clone(), profile.name.clone().into()))
            .collect();
        for id in chosen {
            if self.profiles.get(id).is_none() {
                options.push((id.clone(), format!("{id} (gone)").into()));
            }
        }
        options
    }
}

impl Form for TeamForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        let mut needs = self.identity.needs(cx);
        needs.extend(forms::lacking([
            (self.coordinator.is_some(), "a coordinator"),
            (!self.members.is_empty(), "a member"),
            (self.members.len() <= MAX_MEMBERS, "fewer members"),
        ]));
        needs
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(coordinator) = self.coordinator.clone() else {
            return;
        };
        let id = forms::written(&self.identity.id, cx);
        let command = Command::SaveAgentTeam {
            draft: AgentTeamDraft {
                id: id.clone(),
                name: forms::written(&self.identity.name, cx),
                description: self.identity.description(cx),
                coordinator,
                members: self.members.clone(),
                instructions: forms::written_text(&self.identity.instructions, cx),
            },
            expected_digest: self.digest.clone(),
        };
        let (gateway, page) = (self.gateway.clone(), self.page.clone());
        save(self, &gateway, page, command, Shown::Team(id), window, cx);
    }
}

impl Render for TeamForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let coordinator = {
            let this = this.clone();
            let chosen: Vec<String> = self.coordinator.iter().cloned().collect();
            let options = self
                .options(&chosen)
                .into_iter()
                .map(|(id, name)| (Some(id), name))
                .collect();
            let choice = ui::choice(
                "Coordinator",
                &self.coordinator,
                options,
                move |chosen, _, cx| {
                    this.update(cx, |form, cx| {
                        form.members
                            .retain(|member| Some(member) != chosen.as_ref());
                        form.coordinator = chosen;
                        cx.notify();
                    })
                    .ok();
                },
            );
            ("Coordinator", choice)
        };
        let members = {
            let options = self
                .options(&self.members)
                .into_iter()
                .filter(|(id, _)| Some(id) != self.coordinator.as_ref())
                .collect();
            let chosen = self.members.iter().cloned().collect();
            let several = ui::several(
                "Members",
                "Choose",
                &chosen,
                options,
                move |chosen, _, cx| {
                    this.update(cx, |form, cx| {
                        form.members = in_order(&form.members, chosen);
                        cx.notify();
                    })
                    .ok();
                },
            );
            ("Members", several)
        };
        let few = self.profiles.profiles.len() < 2;
        let verb = if self.digest.is_some() {
            "Save"
        } else {
            "Create team"
        };
        self.identity
            .fields(cx)
            .when(few, |form| {
                form.child(ui::muted(
                    "A team needs two helper profiles or more: one to coordinate and one to do the tasks.",
                    cx,
                ))
            })
            .child(forms::beside(vec![coordinator, members], cx))
            .child(forms::text_field(
                "Shared instructions",
                None,
                &self.identity.instructions,
                cx,
            ))
            .child(forms::footer(self, verb, cx))
    }
}
