//! The pages outside Chat and Settings.
mod activity;
pub mod downloads;
mod home;
pub mod inbox;
pub mod models;
mod projects;
mod running;
mod work;

use crate::act::Act;
use crate::agents::{AgentsPage, Shown};
use crate::extensions::ExtensionsPage;
use crate::files::FilesPage;
use crate::gateway::Gateway;
use crate::gateways::{self, Follow};
use crate::graphs::GraphsPage;
use crate::memory::MemoryPage;
use crate::places::Place;
use crate::schedules::SchedulesPage;
use crate::vault::Vault;
use crate::vault::leases::{Leases, Of};
use crate::waiting::{RequestsAt, Waiting};
use a206_core::{Command, Id, Reply, app};
use activity::Activity;
use downloads::DownloadsPage;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, WeakEntity, Window, div};
use models::ModelsPage;
use std::collections::HashMap;
use work::Work;

pub use projects::open_form as new_project;

/// What every page works with: the gateway, and the way to other places.
#[derive(Clone)]
pub struct Shell {
    pub gateway: Entity<Gateway>,
    pub vault: Entity<Vault>,
    pub workspace: WeakEntity<crate::app::Workspace>,
}

impl Shell {
    /// Open `place` in the workspace, once the view that asks is done: it
    /// may be the one that opens the place.
    pub fn go(&self, place: Place, window: &mut Window, cx: &mut App) {
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| workspace.open(place, window, cx))
                .ok();
        });
    }

    /// Show gateway `name` of the profile in this window, at `place`.
    pub fn switch(&self, name: &str, place: Place, window: &mut Window, cx: &mut App) {
        let (workspace, name) = (self.workspace.clone(), name.to_owned());
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.switch(&name, place, window, cx)
                })
                .ok();
        });
    }

    /// How many things wait for the user's answer.
    pub fn waiting(&self, cx: &App) -> usize {
        let asked = a206_core::waiting::total(&self.gateway.read(cx).snapshot);
        asked + self.vault.read(cx).waiting()
    }

    /// Do `act`, if it can be done then.
    pub fn act(&self, act: Act, window: &mut Window, cx: &mut App) {
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| workspace.act(act, window, cx))
                .ok();
        });
    }

    /// Show `message` of the conversation `thread`.
    pub fn reveal(&self, thread: Id, message: Id, window: &mut Window, cx: &mut App) {
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.reveal(thread, message, window, cx)
                })
                .ok();
        });
    }

    /// Open conversation `thread`, which was just made, and send it `text`,
    /// if there is any.
    pub fn say(&self, thread: Id, text: String, window: &mut Window, cx: &mut App) {
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| workspace.say(thread, text, window, cx))
                .ok();
        });
    }

    /// Open the form for a new agent.
    pub fn new_agent(&self, window: &mut Window, cx: &mut App) {
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| workspace.new_agent(window, cx))
                .ok();
        });
    }

    /// Whether [`Shell::show`] has somewhere to go.
    pub fn can_show(place: app::Place, id: Option<&str>) -> bool {
        Place::of(place, id).is_some()
    }

    /// Open the page that shows what the gateway calls `place`, on the
    /// conversation, project or agent `id`.
    pub fn show(&self, place: app::Place, id: Option<&str>, window: &mut Window, cx: &mut App) {
        let agent = id.filter(|_| place == app::Place::Agent).map(str::to_owned);
        let import = place == app::Place::Import;
        let Some(place) = Place::of(place, id) else {
            return;
        };
        self.go(place, window, cx);
        if import {
            let shell = self.clone();
            window.defer(cx, move |window, cx| {
                crate::imports::open(&shell, window, cx)
            });
        }
        if let Some(agent) = agent {
            let workspace = self.workspace.clone();
            window.defer(cx, move |_, cx| {
                workspace
                    .update(cx, |workspace, cx| workspace.show_agent(agent, cx))
                    .ok();
            });
        }
    }

    /// Send `command`, which makes a conversation, and open that.
    pub fn start(&self, doing: &'static str, command: Command, window: &mut Window, cx: &mut App) {
        let (shell, handle) = (self.clone(), window.window_handle());
        self.gateway.update(cx, |gateway, cx| {
            gateway.call(doing, command, cx, move |_, result, cx| {
                let Ok(Reply::Thread(thread)) = result else {
                    return;
                };
                // Once the gateway is free: what opens reads it.
                cx.defer(move |cx| {
                    handle
                        .update(cx, |_, window, cx| {
                            shell.go(Place::Chat(Some(thread.id)), window, cx);
                        })
                        .ok();
                });
            });
        });
    }

    /// Send `command`; a refusal shows in the window's banner, labelled with
    /// `doing`.
    pub fn send(&self, doing: &'static str, command: Command, cx: &mut App) {
        self.gateway
            .update(cx, |gateway, cx| gateway.send(doing, command, cx));
    }
}

pub struct Pages {
    pub shell: Shell,
    place: Place,
    /// Open `app_requests` targeting the currently open workspace page.
    requests: Entity<RequestsAt>,
    /// Reads the profile's other gateways while a page shows them.
    others: Option<Follow>,
    /// The Inbox's cards, by conversation.
    waiting: HashMap<Id, Entity<Waiting>>,
    /// What agents want to lend each other, in the Inbox.
    lent: Entity<Leases>,
    /// Pages with something of their own to remember, kept once opened.
    activity: Option<Entity<Activity>>,
    work: Option<Entity<Work>>,
    agents: Option<Entity<AgentsPage>>,
    schedules: Option<Entity<SchedulesPage>>,
    graphs: Option<Entity<GraphsPage>>,
    extensions: Option<Entity<ExtensionsPage>>,
    files: Option<Entity<FilesPage>>,
    memory: Option<Entity<MemoryPage>>,
    models: Option<Entity<ModelsPage>>,
    downloads: Option<Entity<DownloadsPage>>,
}

impl Pages {
    pub fn new(shell: Shell, cx: &mut Context<Self>) -> Self {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        cx.observe(&shell.vault, |_, _, cx| cx.notify()).detach();
        let requests = cx.new(|cx| RequestsAt::new(shell.clone(), Some(app::Place::Home), cx));
        Self {
            lent: cx.new(|cx| Leases::new(shell.clone(), Of::Waiting, cx)),
            shell,
            place: Place::Home,
            requests,
            others: None,
            waiting: HashMap::new(),
            activity: None,
            work: None,
            agents: None,
            schedules: None,
            graphs: None,
            extensions: None,
            files: None,
            memory: None,
            models: None,
            downloads: None,
        }
    }

    /// Show `place`, and in it what it names.
    pub fn open(&mut self, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        let before = std::mem::replace(&mut self.place, place);
        let (target_place, target_id) = match place {
            Place::Inbox | Place::Chat(_) | Place::Settings(_) => (None, None),
            other => {
                let (p, id) = other.to_app_place();
                (Some(p), id)
            }
        };
        self.requests.update(cx, |requests, cx| {
            requests.set_target(target_place, target_id, cx);
        });
        let shows_others = matches!(place, Place::Inbox | Place::Running);
        if !shows_others {
            self.others = None;
        } else if self.others.is_none() {
            self.others = Some(gateways::follow(&self.shell, cx));
        }
        // Nothing tells the page that files changed: opening it, or asking for
        // it again, reads them.
        if place == Place::Agents
            && let Some(agents) = &self.agents
        {
            agents.update(cx, |agents, cx| agents.reread(cx));
        }
        if place == Place::Extensions
            && before != place
            && let Some(extensions) = &self.extensions
        {
            extensions.update(cx, |extensions, cx| extensions.reread(cx));
        }
        if let Place::Files(project) = place {
            let fresh = self.files.is_none();
            self.files(cx).update(cx, |files, cx| {
                if let Some(project) = project {
                    files.show(project, cx);
                }
                if !fresh && !matches!(before, Place::Files(_)) {
                    files.reread(cx);
                }
            });
        }
        if let Place::Memory(project) = place {
            let fresh = self.memory.is_none();
            self.memory(window, cx).update(cx, |memory, cx| {
                if let Some(project) = project {
                    memory.show(project, cx);
                }
                if !fresh && !matches!(before, Place::Memory(_)) {
                    memory.reread(cx);
                }
            });
        }
        if let Place::Work(Some(project)) = place {
            self.work(window, cx)
                .update(cx, |work, cx| work.show(project, cx));
        }
        if let Place::Models(Some(engine)) = place {
            self.models(window, cx)
                .update(cx, |models, cx| models.select_engine(engine, cx));
        }
        cx.notify();
    }

    /// Open the form for a new agent.
    pub fn new_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.agents(cx).update(cx, |agents, cx| {
            crate::agents::new_agent(agents, window, cx);
        });
    }

    /// Show the agent `id` on the Agents page.
    pub fn show_agent(&mut self, id: String, cx: &mut Context<Self>) {
        self.agents(cx)
            .update(cx, |agents, cx| agents.show(Shown::Agent(id), cx));
    }

    fn agents(&mut self, cx: &mut Context<Self>) -> Entity<AgentsPage> {
        let shell = self.shell.clone();
        self.agents
            .get_or_insert_with(|| {
                let entity = cx.new(|cx| AgentsPage::new(shell, cx));
                cx.observe(&entity, |_, _, cx| cx.notify()).detach();
                entity
            })
            .clone()
    }

    fn files(&mut self, cx: &mut Context<Self>) -> Entity<FilesPage> {
        let shell = self.shell.clone();
        self.files
            .get_or_insert_with(|| {
                let entity = cx.new(|cx| FilesPage::new(shell, cx));
                cx.observe(&entity, |_, _, cx| cx.notify()).detach();
                entity
            })
            .clone()
    }

    fn memory(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<MemoryPage> {
        let shell = self.shell.clone();
        self.memory
            .get_or_insert_with(|| {
                let entity = cx.new(|cx| MemoryPage::new(shell, window, cx));
                cx.observe(&entity, |_, _, cx| cx.notify()).detach();
                entity
            })
            .clone()
    }

    fn work(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<Work> {
        let shell = self.shell.clone();
        self.work
            .get_or_insert_with(|| {
                let entity = cx.new(|cx| Work::new(shell, window, cx));
                cx.observe(&entity, |_, _, cx| cx.notify()).detach();
                entity
            })
            .clone()
    }

    fn models(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<ModelsPage> {
        let shell = self.shell.clone();
        self.models
            .get_or_insert_with(|| cx.new(|cx| ModelsPage::new(shell, window, cx)))
            .clone()
    }

    fn downloads(&mut self, cx: &mut Context<Self>) -> Entity<DownloadsPage> {
        let shell = self.shell.clone();
        self.downloads
            .get_or_insert_with(|| cx.new(|cx| DownloadsPage::new(shell, cx)))
            .clone()
    }
}

impl Render for Pages {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (req_targets, body) = match self.place {
            Place::Home => (
                vec![(app::Place::Home, None)],
                home::render(self, window, cx).into_any_element(),
            ),
            Place::Inbox => return inbox::render(self, cx).into_any_element(),
            Place::Projects => (
                vec![(app::Place::Projects, None)],
                projects::render(self, cx).into_any_element(),
            ),
            Place::Running => (
                vec![(app::Place::Running, None)],
                running::render(self, cx).into_any_element(),
            ),
            Place::Models(_) => (
                vec![(app::Place::Models, None)],
                self.models(window, cx).into_any_element(),
            ),
            Place::Downloads => (
                vec![(app::Place::Downloads, None)],
                self.downloads(cx).into_any_element(),
            ),
            Place::Activity => {
                let shell = self.shell.clone();
                let view = self
                    .activity
                    .get_or_insert_with(|| cx.new(|cx| Activity::new(shell, cx)))
                    .clone()
                    .into_any_element();
                (vec![(app::Place::Activity, None)], view)
            }
            Place::Work(_) => {
                let work = self.work(window, cx);
                let project = work.read(cx).active_project(cx).map(|id| id.to_string());
                (vec![(app::Place::Work, project)], work.into_any_element())
            }
            Place::Agents => {
                let agents = self.agents(cx);
                let mut targets = vec![(app::Place::Agents, None)];
                if let Some(agent_id) = agents.read(cx).active_agent() {
                    targets.push((app::Place::Agent, Some(agent_id)));
                }
                (targets, agents.into_any_element())
            }
            Place::Files(_) => {
                let files = self.files(cx);
                let project = files.read(cx).active_project(cx).map(|id| id.to_string());
                (
                    vec![(app::Place::Documents, project)],
                    files.into_any_element(),
                )
            }
            Place::Memory(_) => {
                let memory = self.memory(window, cx);
                let project = memory.read(cx).active_project(cx).map(|id| id.to_string());
                (
                    vec![(app::Place::Memory, project)],
                    memory.into_any_element(),
                )
            }
            Place::Graphs => {
                let shell = self.shell.clone();
                let view = self
                    .graphs
                    .get_or_insert_with(|| cx.new(|cx| GraphsPage::new(shell, cx)))
                    .clone()
                    .into_any_element();
                (vec![(app::Place::Graphs, None)], view)
            }
            Place::Extensions => {
                let shell = self.shell.clone();
                let view = self
                    .extensions
                    .get_or_insert_with(|| cx.new(|cx| ExtensionsPage::new(shell, cx)))
                    .clone()
                    .into_any_element();
                (vec![(app::Place::Extensions, None)], view)
            }
            Place::Schedules => {
                let shell = self.shell.clone();
                let view = self
                    .schedules
                    .get_or_insert_with(|| cx.new(|cx| SchedulesPage::new(shell, cx)))
                    .clone()
                    .into_any_element();
                (vec![(app::Place::Schedules, None)], view)
            }
            // The workspace shows these itself.
            Place::Chat(_) | Place::Settings(_) => return div().into_any_element(),
        };
        self.requests.update(cx, |requests, cx| {
            requests.set_targets(req_targets, cx);
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.requests.clone())
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }
}
