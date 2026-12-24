//! Settings: its sections listed beside the one that is open.
mod appearance;
mod gateway_page;

use crate::gateway::Gateway;
use crate::places::Section;
use crate::ui;
use future_css_gpui::components::{Icon, IconSize};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, ClickEvent, Context, Entity, SharedString, Window, div};

pub struct SettingsArea {
    gateway: Entity<Gateway>,
    section: Section,
}

impl SettingsArea {
    pub fn new(gateway: Entity<Gateway>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&gateway, |_, _, cx| cx.notify()).detach();
        Self {
            gateway,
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
            Section::Appearance => appearance::render(&self.gateway, window, cx).into_any_element(),
            Section::Gateway => gateway_page::render(&self.gateway, cx).into_any_element(),
            other => crate::pages::not_yet(other.icon(), other.label(), cx).into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .child(self.list(cx))
            .child(div().flex_1().min_w_0().h_full().child(body))
    }
}
