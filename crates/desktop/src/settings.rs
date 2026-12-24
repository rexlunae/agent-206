//! Settings: its sections listed beside the one that is open.
mod appearance;
mod gateway_page;

use crate::gateway::Gateway;
use crate::places::Section;
use crate::ui::Colors;
use future_css_gpui::components::{Icon, IconSize, Text, TextRole, TextTone};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, ClickEvent, Context, Entity, SharedString, Window, div, px};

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
        let c = Colors::of(cx);
        let mut column = div().flex().flex_col().py_1();
        let mut group = "";
        for section in Section::ALL {
            if section.group() != group {
                group = section.group();
                column = column.child(
                    div().px_3().pt_3().pb_1().child(
                        Text::new(group)
                            .role(TextRole::Overline)
                            .tone(TextTone::Muted),
                    ),
                );
            }
            let current = section == self.section;
            column = column.child(
                div()
                    .id(SharedString::from(format!("settings-{}", section.label())))
                    .flex()
                    .items_center()
                    .gap_2()
                    .mx_1()
                    .px_2()
                    .h(px(32.))
                    .rounded_md()
                    .cursor_pointer()
                    .text_sm()
                    .when(current, |row| {
                        row.bg(c.nav_selected).text_color(c.nav_selected_text)
                    })
                    .when(!current, |row| row.hover(|row| row.bg(c.hover)))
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
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(240.))
            .h_full()
            .bg(c.surface)
            .border_r_1()
            .border_color(c.border_subtle)
            .child(
                div()
                    .flex()
                    .items_center()
                    .px_3()
                    .h(px(52.))
                    .flex_none()
                    .border_b_1()
                    .border_color(c.border_subtle)
                    .child(Text::new("Settings").role(TextRole::Heading5)),
            )
            .child(
                div()
                    .id("settings-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(column),
            )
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
