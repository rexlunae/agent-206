//! Settings: its sections listed beside the one that is open.
mod appearance;
mod gateway_page;
mod general;

use crate::commands::CommandsPage;
use crate::pages::Shell;
use crate::places::Section;
use crate::{ui, vault};
use future_css_gpui::components::{Icon, IconSize};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, ClickEvent, Context, Entity, SharedString, Window, div};

pub struct SettingsArea {
    shell: Shell,
    section: Section,
    commands: Entity<CommandsPage>,
}

impl SettingsArea {
    pub fn new(shell: Shell, cx: &mut Context<Self>) -> Self {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        cx.observe(&shell.vault, |_, _, cx| cx.notify()).detach();
        Self {
            commands: cx.new(|cx| CommandsPage::new(shell.clone(), cx)),
            shell,
            section: Section::General,
        }
    }

    pub fn open(&mut self, section: Section, cx: &mut Context<Self>) {
        self.section = section;
        cx.notify();
    }

    fn list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut column = div().flex().flex_col().py_1();
        let mut group = "";
        for section in Section::ALL {
            if section.group() != group {
                group = section.group();
                column = column.child(ui::list_heading(group));
            }
            let id = format!("settings-{}", section.label());
            column = column.child(
                ui::list_row(id, section == self.section, cx)
                    .child(
                        Icon::new(
                            SharedString::from(format!("settings-icon-{}", section.label())),
                            section.icon(),
                        )
                        .size(IconSize::Sm)
                        .decorative(),
                    )
                    .child(section.label())
                    .on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| this.open(section, cx)),
                    ),
            );
        }
        ui::list_pane("settings-list", "Settings", None, None, column, cx)
    }
}

impl Render for SettingsArea {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let section = self.section;
        let body: AnyElement = match section {
            Section::Appearance => {
                appearance::render(&self.shell.gateway, window, cx).into_any_element()
            }
            Section::General => general::render(&self.shell, cx).into_any_element(),
            Section::Gateway => gateway_page::render(&self.shell.gateway, cx).into_any_element(),
            Section::Connections => crate::providers::render(&self.shell, cx).into_any_element(),
            Section::Messengers => crate::messengers::render(&self.shell, cx).into_any_element(),
            Section::Tools => self.commands.clone().into_any_element(),
            Section::Security => vault::page::render(&self.shell.vault, cx).into_any_element(),
            other => crate::pages::not_yet(other.icon(), other.label(), cx).into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .child(self.list(cx))
            .child(div().flex_1().min_w_0().h_full().child(body))
    }
}
