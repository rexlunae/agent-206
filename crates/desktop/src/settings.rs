//! Settings: its sections listed beside the one that is open.
mod appearance;
pub mod gateway_page;
pub mod general;

use crate::commands::CommandsPage;
use crate::gateways::{HealthChecks, Paired};
use crate::layout::Column;
use crate::pages::Shell;
use crate::places::{Place, Section};
use crate::vault::leases::{Leases, Of};
use crate::waiting::RequestsAt;
use crate::{ui, vault};
use future_css_gpui::components::{Icon, IconSize};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, ClickEvent, Context, Entity, SharedString, Window, div};

pub struct SettingsArea {
    shell: Shell,
    section: Section,
    commands: Entity<CommandsPage>,
    requests: Entity<RequestsAt>,
    health: Entity<HealthChecks>,
    paired: Entity<Paired>,
    /// What agents lent each other, on Vault & security.
    lent: Entity<Leases>,
}

impl SettingsArea {
    pub fn new(shell: Shell, cx: &mut Context<Self>) -> Self {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        cx.observe(&shell.vault, |_, _, cx| cx.notify()).detach();
        let section = Section::General;
        let requests =
            cx.new(|cx| RequestsAt::new(shell.clone(), Some(section.to_app_place()), cx));
        Self {
            commands: cx.new(|cx| CommandsPage::new(shell.clone(), cx)),
            requests,
            health: cx.new(|_| HealthChecks::new(shell.gateway.clone())),
            paired: cx.new(|cx| Paired::new(shell.gateway.clone(), cx)),
            lent: cx.new(|cx| Leases::new(shell.clone(), Of::All, cx)),
            shell,
            section,
        }
    }

    pub fn open(&mut self, section: Section, cx: &mut Context<Self>) {
        self.section = section;
        self.requests.update(cx, |requests, cx| {
            requests.set_target(Some(section.to_app_place()), None, cx);
        });
        cx.notify();
    }

    fn list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut column = div().flex().flex_col().py_1();
        let mut group = "";
        let sealed = self.shell.gateway.read(cx).is_sealed();
        let sections = Section::ALL.into_iter();
        for section in sections.filter(|section| Place::Settings(*section).is_in(sealed)) {
            if section.group() != group {
                group = section.group();
                column = column.child(ui::list_heading(group));
            }
            let id = format!("settings-{}", section.label());
            column = column.child(
                ui::list_row(id.clone(), section == self.section, cx)
                    .debug_selector(move || id)
                    .child(
                        Icon::new(
                            SharedString::from(format!("settings-icon-{}", section.label())),
                            section.icon(),
                        )
                        .size(IconSize::Sm)
                        .decorative(),
                    )
                    .child(section.label())
                    // Through the window, whose title and search name it.
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.shell.go(Place::Settings(section), window, cx);
                    })),
            );
        }
        ui::list_pane(Column::Settings, None, None, column, cx)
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
            Section::Gateway => {
                gateway_page::render(&self.shell, &self.paired, &self.health, cx).into_any_element()
            }
            Section::Connections => crate::providers::render(&self.shell, cx).into_any_element(),
            Section::Messengers => crate::messengers::render(&self.shell, cx).into_any_element(),
            Section::Tools => self.commands.clone().into_any_element(),
            Section::Security => {
                vault::page::render(&self.shell, &self.lent, cx).into_any_element()
            }
            Section::Joshua => crate::joshua::render(&self.shell, cx).into_any_element(),
        };
        div().size_full().flex().child(self.list(cx)).child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .child(self.requests.clone())
                .child(div().flex_1().min_h_0().child(body)),
        )
    }
}
