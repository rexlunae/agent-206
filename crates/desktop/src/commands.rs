//! Commands & git: the folders agents may use outside their projects, the
//! projects whose commands may run, the programs those commands find, and the
//! accounts git uses.
mod folders;
mod git;
mod programs;

use crate::gateway::{self, Fresh};
use crate::pages::Shell;
use crate::{trust, ui};
use a206_core::{Agents, Command};
use future_css_gpui::IconName;
use future_css_gpui::components::{Icon, IconSize};
use gpui_kit::prelude::*;
use gpui_kit::{Context, SharedString, Window, div};

pub struct CommandsPage {
    shell: Shell,
    /// Whose names the folders are shown with.
    agents: Fresh<Agents>,
}

impl CommandsPage {
    pub fn new(shell: Shell, cx: &mut Context<Self>) -> Self {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        cx.observe(&shell.vault, |_, _, cx| cx.notify()).detach();
        Self {
            shell,
            agents: Fresh::default(),
        }
    }

    fn agents(&mut self) -> &mut Fresh<Agents> {
        &mut self.agents
    }
}

impl Render for CommandsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let gateway = self.shell.gateway.clone();
        gateway::keep_fresh(
            self,
            &gateway,
            Self::agents,
            |_| Command::Agents,
            gateway::agents,
            cx,
        );
        let body = div()
            .flex()
            .flex_col()
            .gap_4()
            .child(folders::card(&self.shell, self.agents.value.as_ref(), cx))
            .child(trust::card(&self.shell, cx))
            .child(programs::card(&self.shell, cx))
            .child(git::card(&self.shell, cx));
        ui::page(
            "commands",
            IconName::Terminal,
            "Commands & git",
            div(),
            body,
            cx,
        )
    }
}

/// The icon a row starts with.
pub fn icon(row: &str, icon: IconName) -> Icon {
    Icon::new(SharedString::from(format!("{row}-icon")), icon)
        .size(IconSize::Sm)
        .decorative()
}
