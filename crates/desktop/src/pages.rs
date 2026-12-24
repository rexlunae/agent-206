//! The pages outside Chat and Settings.
mod home;
pub mod inbox;

use crate::gateway::Gateway;
use crate::places::Place;
use crate::ui;
use crate::waiting::Waiting;
use a206_core::Id;
use future_css_gpui::IconName;
use future_css_gpui::components::EmptyState;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, WeakEntity, Window, div};
use std::collections::HashMap;

pub struct Pages {
    pub gateway: Entity<Gateway>,
    pub workspace: WeakEntity<crate::app::Workspace>,
    pub place: Place,
    /// The Inbox's cards, by conversation.
    waiting: HashMap<Id, Entity<Waiting>>,
}

impl Pages {
    pub fn new(
        gateway: Entity<Gateway>,
        workspace: WeakEntity<crate::app::Workspace>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&gateway, |_, _, cx| cx.notify()).detach();
        Self {
            gateway,
            workspace,
            place: Place::Home,
            waiting: HashMap::new(),
        }
    }

    /// Open `place` in the workspace.
    pub fn go(&self, place: Place, window: &mut Window, cx: &mut App) {
        if let Some(workspace) = self.workspace.upgrade() {
            workspace.update(cx, |workspace, cx| workspace.open(place, window, cx));
        }
    }
}

impl Render for Pages {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.place {
            Place::Home => home::render(self, window, cx).into_any_element(),
            Place::Inbox => inbox::render(self, cx).into_any_element(),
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
