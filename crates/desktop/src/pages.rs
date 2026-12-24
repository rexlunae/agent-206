//! The pages outside Chat and Settings.
mod activity;
mod home;
pub mod inbox;
mod projects;
mod running;
mod work;

use crate::gateway::Gateway;
use crate::places::Place;
use crate::ui;
use crate::waiting::Waiting;
use a206_core::{Command, Id, Reply};
use activity::Activity;
use future_css_gpui::IconName;
use future_css_gpui::components::EmptyState;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, WeakEntity, Window, div};
use std::collections::HashMap;
use work::Work;

/// What every page works with: the gateway, and the way to other places.
#[derive(Clone)]
pub struct Shell {
    pub gateway: Entity<Gateway>,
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
    /// The Inbox's cards, by conversation.
    waiting: HashMap<Id, Entity<Waiting>>,
    /// Pages with something of their own to remember, kept once opened.
    activity: Option<Entity<Activity>>,
    work: Option<Entity<Work>>,
}

impl Pages {
    pub fn new(shell: Shell, cx: &mut Context<Self>) -> Self {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        Self {
            shell,
            place: Place::Home,
            waiting: HashMap::new(),
            activity: None,
            work: None,
        }
    }

    /// Show `place`, and in it what it names.
    pub fn open(&mut self, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        self.place = place;
        if let Place::Work(Some(project)) = place {
            self.work(window, cx)
                .update(cx, |work, cx| work.show(project, cx));
        }
        cx.notify();
    }

    fn work(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<Work> {
        let shell = self.shell.clone();
        self.work
            .get_or_insert_with(|| cx.new(|cx| Work::new(shell, window, cx)))
            .clone()
    }
}

impl Render for Pages {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.place {
            Place::Home => home::render(self, window, cx).into_any_element(),
            Place::Inbox => inbox::render(self, cx).into_any_element(),
            Place::Projects => projects::render(self, cx).into_any_element(),
            Place::Running => running::render(self, cx).into_any_element(),
            Place::Activity => {
                let shell = self.shell.clone();
                self.activity
                    .get_or_insert_with(|| cx.new(|cx| Activity::new(shell, cx)))
                    .clone()
                    .into_any_element()
            }
            Place::Work(_) => self.work(window, cx).into_any_element(),
            other => not_yet(other.icon(), other.label(), cx).into_any_element(),
        }
    }
}

/// A page this app does not show yet.
pub fn not_yet(icon: IconName, title: &'static str, cx: &App) -> impl IntoElement {
    ui::page(
        "not-yet",
        icon,
        title,
        div(),
        EmptyState::new("not-yet-empty", "Not in this app yet")
            .icon(icon)
            .description("This page is still in the web client."),
        cx,
    )
}
