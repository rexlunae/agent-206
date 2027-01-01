//! Choosing what answers, in two steps: the provider, then one of its models.
//! Another provider's models are read afresh before they are offered. A coding
//! agent with its own sign-in stands beside the providers where one may
//! answer; it chooses its model itself.
use super::{Choice, Models};
use crate::gateway::{self, Gateway};
use crate::ui;
use a206_core::{Command, ErrorReport, Id, ModelKey, Reply, Snapshot, words};
use gpui_kit::component::button::Button;
use gpui_kit::component::menu::DropdownMenu;
use gpui_kit::component::searchable_list::SearchableVec;
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::{Disableable, IndexPath, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Entity, EventEmitter, SharedString, Window, px};

/// Where replies come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Provider(Id),
    /// The coding agent with this id.
    Agent(String),
}

/// What the user settled on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Picked {
    Model(ModelKey),
    Agent(String),
    /// Nothing, where that is offered.
    Nothing,
}

/// What answers now, as whoever holds the choice says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Now {
    pub model: Option<ModelKey>,
    /// The coding agent that answers instead of a model.
    pub agent: Option<String>,
}

impl Now {
    fn source(&self) -> Option<Source> {
        match (&self.agent, &self.model) {
            (Some(agent), _) => Some(Source::Agent(agent.clone())),
            (None, Some(model)) => Some(Source::Provider(model.provider)),
            (None, None) => None,
        }
    }
}

type Chosen = SelectEvent<SearchableVec<Choice<ModelKey>>>;

/// Which list of models is offered: whose, and when it was read.
type Listed = (Option<Id>, Option<u64>);

/// The models of a provider on their way.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Reading {
    provider: Id,
    /// When the gateway read them, once it did: they are here with the
    /// snapshot that has that list.
    read: Option<u64>,
}

pub struct ModelPick {
    gateway: Entity<Gateway>,
    now: Now,
    /// The provider chosen before one of its models is.
    switched: Option<Id>,
    /// What to say for no choice, where that can be chosen.
    nothing: Option<&'static str>,
    /// Whether a coding agent may be chosen.
    agents: bool,
    /// Whether what answers stays the coding agent that does.
    fixed: bool,
    models: Models<ModelKey>,
    listed: Listed,
    reading: Option<Reading>,
    /// Whose models could not be read, and why.
    failure: Option<(Id, ErrorReport)>,
}

impl EventEmitter<Picked> for ModelPick {}

impl ModelPick {
    pub fn new(
        gateway: &Entity<Gateway>,
        now: Now,
        nothing: Option<&'static str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let models = cx.new(|cx| {
            SelectState::new(SearchableVec::new(Vec::new()), None, window, cx).searchable(true)
        });
        cx.subscribe_in(&models, window, |_, _, event: &Chosen, _, cx| {
            if let SelectEvent::Confirm(Some(model)) = event {
                cx.emit(Picked::Model(model.clone()));
            }
        })
        .detach();
        cx.observe_in(gateway, window, |this, _, window, cx| {
            this.arrived(cx);
            if this.listed != this.listing(cx) {
                this.list(window, cx);
            }
            cx.notify();
        })
        .detach();
        let mut pick = Self {
            gateway: gateway.clone(),
            now,
            switched: None,
            nothing,
            agents: false,
            fixed: false,
            models,
            listed: (None, None),
            reading: None,
            failure: None,
        };
        pick.list(window, cx);
        pick
    }

    /// Take on what answers now. A provider switched to is left when that
    /// changed.
    pub fn follow(&mut self, now: Now, window: &mut Window, cx: &mut Context<Self>) {
        if self.now != now {
            self.now = now;
            self.switched = None;
            self.list(window, cx);
        }
    }

    /// Show what answers now again, after what was chosen was refused.
    pub fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.list(window, cx);
    }

    /// Whether a coding agent may be chosen too, and whether one that answers
    /// may be left.
    pub fn agents(&mut self, offered: bool, fixed: bool) {
        self.agents = offered;
        self.fixed = fixed;
    }

    /// Whether what is shown is what answers: no other provider is waiting
    /// for one of its models to be chosen.
    pub fn settled(&self) -> bool {
        self.switched.is_none()
    }

    /// What is shown: the first provider while a model must still be chosen.
    fn shown(&self, cx: &App) -> Option<Source> {
        let first = || {
            let settings = self.gateway.read(cx).settings();
            let first = settings.providers.first();
            first.filter(|_| self.nothing.is_none()).map(|p| p.id)
        };
        let switched = self.switched.map(Source::Provider);
        switched
            .or_else(|| self.now.source())
            .or_else(|| first().map(Source::Provider))
    }

    fn provider(&self, cx: &App) -> Option<Id> {
        match self.shown(cx)? {
            Source::Provider(id) => Some(id),
            Source::Agent(_) => None,
        }
    }

    fn listing(&self, cx: &App) -> Listed {
        let provider = self.provider(cx);
        let snapshot = &self.gateway.read(cx).snapshot;
        let catalog = provider.and_then(|provider| snapshot.catalog(provider));
        (provider, catalog.map(|catalog| catalog.fetched_at))
    }

    /// Offer the models of the provider shown.
    fn list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.listed = self.listing(cx);
        let snapshot = self.gateway.read(cx).snapshot.clone();
        let provider = self.provider(cx);
        // When switching providers (or leaving a coding agent), do not
        // pre-select an unlisted model from the previous selection.
        let current = (self.switched.is_none() && self.now.agent.is_none())
            .then_some(self.now.model.as_ref())
            .flatten()
            .filter(|model| Some(model.provider) == provider);
        let choices = choices(&snapshot, provider, current);
        let at = choices
            .iter()
            .position(|choice| Some(&choice.model) == current);
        self.models.update(cx, |models, cx| {
            models.set_items(SearchableVec::new(choices), window, cx);
            models.set_selected_index(at.map(IndexPath::new), window, cx);
        });
        cx.notify();
    }

    fn choose(&mut self, source: Option<Source>, window: &mut Window, cx: &mut Context<Self>) {
        if self.shown(cx) == source {
            return;
        }
        self.failure = None;
        if self.now.source() == source {
            // Back from a provider none of whose models was chosen.
            self.switched = None;
        } else {
            match &source {
                None => cx.emit(Picked::Nothing),
                Some(Source::Agent(agent)) => cx.emit(Picked::Agent(agent.clone())),
                Some(Source::Provider(provider)) => {
                    let known = self.now.model.as_ref().filter(|m| m.provider == *provider);
                    let listed = known.filter(|model| {
                        self.gateway
                            .read(cx)
                            .snapshot
                            .catalog(*provider)
                            .is_some_and(|c| c.models.iter().any(|m| m.key == **model))
                    });
                    match listed {
                        // A coding agent answers instead of this one, and the
                        // previously selected model is still offered.
                        Some(model) => cx.emit(Picked::Model(model.clone())),
                        None => self.switched = Some(*provider),
                    }
                }
            }
        }
        if let Some(Source::Provider(provider)) = source {
            self.read(provider, window, cx);
        }
        self.list(window, cx);
    }

    /// Read the models of `provider` again.
    fn read(&mut self, provider: Id, window: &Window, cx: &mut Context<Self>) {
        self.reading = Some(Reading {
            provider,
            read: None,
        });
        self.failure = None;
        let gateway = self.gateway.clone();
        gateway::change(
            &gateway,
            "Loading models",
            Command::RefreshCatalog { provider },
            window,
            cx,
            move |this, result, window, cx| {
                // The answer for a provider left since changes nothing.
                if this
                    .reading
                    .is_none_or(|reading| reading.provider != provider)
                {
                    return;
                }
                this.reading = None;
                match result {
                    Ok(Reply::Catalog(catalog)) => {
                        this.reading = Some(Reading {
                            provider,
                            read: Some(catalog.fetched_at),
                        });
                        this.arrived(cx);
                    }
                    Ok(_) => {}
                    Err(report) => this.failure = Some((provider, report)),
                }
                this.list(window, cx);
            },
        );
        cx.notify();
    }

    /// See whether the snapshot has the models that were read.
    fn arrived(&mut self, cx: &App) {
        if let Some(Reading {
            provider,
            read: Some(at),
        }) = self.reading
        {
            let snapshot = &self.gateway.read(cx).snapshot;
            let catalog = snapshot.catalog(provider);
            if catalog.is_some_and(|catalog| catalog.fetched_at >= at) {
                self.reading = None;
            }
        }
    }

    /// The menu of providers.
    pub fn provider_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let gateway = self.gateway.read(cx);
        let settings = gateway.settings();
        let providers = a206_core::providers::names(&settings.providers);
        let mut offered: Vec<(Source, SharedString)> = Vec::new();
        for (id, name) in providers {
            let provider = gateway.snapshot.provider(id);
            let name = provider.map_or(name.clone(), |p| words::with_mark(p, name));
            offered.push((Source::Provider(id), name.into()));
        }
        let agents = settings.backends.iter().filter_map(|b| b.agent.as_ref());
        // The one that answers now shows even where none may be chosen.
        let agents = agents.filter(|a| self.agents || self.now.agent.as_ref() == Some(&a.id));
        let agents: Vec<_> = agents
            .map(|agent| (Source::Agent(agent.id.clone()), agent.label.clone().into()))
            .collect();
        let shown = self.shown(cx);
        let label = match &shown {
            None => self.nothing.unwrap_or("Choose a provider").into(),
            Some(shown) => offered
                .iter()
                .chain(&agents)
                .find(|(source, _)| source == shown)
                .map(|(_, name)| name.clone())
                .unwrap_or_else(|| match shown {
                    Source::Provider(_) => "Removed provider".into(),
                    Source::Agent(agent) => agent.clone().into(),
                }),
        };
        let (this, nothing) = (cx.entity().downgrade(), self.nothing);
        let button = Button::new("provider")
            .outline()
            .small()
            .label(label)
            .accessibility_label("Provider")
            .dropdown_caret(true)
            .disabled(!gateway.ready() || (self.fixed && self.now.agent.is_some()));
        let menu = button.dropdown_menu(move |mut menu, _, _| {
            let entry = |source: Option<Source>, name: SharedString| {
                let this = this.clone();
                ui::menu_item(name)
                    .checked(source == shown)
                    .on_click(move |_, window, cx| {
                        this.update(cx, |this, cx| this.choose(source.clone(), window, cx))
                            .ok();
                    })
            };
            if let Some(nothing) = nothing {
                menu = menu.item(entry(None, nothing.into()));
            }
            if offered.is_empty() && agents.is_empty() {
                menu = menu.label("No providers yet");
            }
            let grouped = !agents.is_empty();
            if grouped && !offered.is_empty() {
                menu = menu.label("Model providers");
            }
            for (source, name) in &offered {
                menu = menu.item(entry(Some(source.clone()), name.clone()));
            }
            if grouped {
                menu = menu.label("Coding agents");
            }
            for (source, name) in &agents {
                menu = menu.item(entry(Some(source.clone()), name.clone()));
            }
            menu.max_h(px(360.)).scrollable(true)
        });
        ui::marked("Provider", menu)
    }

    /// The menu of the models of the provider shown; `None` where there is
    /// none to choose.
    pub fn model_menu(&self, cx: &App) -> Option<AnyElement> {
        let provider = self.provider(cx)?;
        let reading = self.reading.is_some_and(|r| r.provider == provider);
        let snapshot = &self.gateway.read(cx).snapshot;
        let current = (self.switched.is_none() && self.now.agent.is_none())
            .then_some(self.now.model.as_ref())
            .flatten()
            .filter(|model| model.provider == provider);
        let none = snapshot
            .catalog(provider)
            .is_none_or(|catalog| catalog.models.is_empty())
            && current.is_none();
        let menu = Select::new(&self.models)
            .small()
            .accessibility_label("Model")
            .menu_width(px(380.))
            .placeholder(match (reading, none) {
                (true, _) => "Loading models…",
                (false, true) => "No models loaded",
                (false, false) => "Choose a model",
            })
            .search_placeholder("Find a model")
            .empty(move |_, cx| {
                ui::muted(
                    if none {
                        "No models loaded."
                    } else {
                        "No model is called that."
                    },
                    cx,
                )
                .p_3()
            })
            .disabled(reading || !self.gateway.read(cx).ready());
        Some(ui::filled("Model", menu))
    }

    /// Why the models of the provider shown are not there.
    pub fn failure(&self, cx: &App) -> Option<&ErrorReport> {
        let (whose, report) = self.failure.as_ref()?;
        (self.provider(cx) == Some(*whose)).then_some(report)
    }

    /// The button that reads the models again.
    pub fn read_again(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let provider = self.provider(cx)?;
        let idle = self.reading.is_none() && self.gateway.read(cx).ready();
        Some(ui::reload(
            "Read the models again",
            idle,
            cx.listener(move |this, _, window, cx| this.read(provider, window, cx)),
        ))
    }
}

/// The models of `provider`. A `current` one that it no longer lists stays,
/// but cannot be chosen anew.
fn choices(
    snapshot: &Snapshot,
    provider: Option<Id>,
    current: Option<&ModelKey>,
) -> Vec<Choice<ModelKey>> {
    let catalog = provider.and_then(|provider| snapshot.catalog(provider));
    let models = catalog.into_iter().flat_map(|catalog| &catalog.models);
    let mut choices: Vec<_> = models
        .map(|model| Choice {
            model: model.key.clone(),
            label: model.name.clone().into(),
            ambiguous: false,
        })
        .collect();
    if let Some(current) = current
        && !choices.iter().any(|choice| choice.model == *current)
    {
        choices.insert(
            0,
            Choice {
                model: current.clone(),
                label: format!("{} (not listed now)", current.model).into(),
                ambiguous: true,
            },
        );
    }
    choices
}
