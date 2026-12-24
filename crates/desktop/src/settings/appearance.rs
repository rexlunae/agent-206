//! Appearance: the design, its palette, light or dark, and contrast. Each
//! choice is saved on the gateway at once, as the web client does.
use crate::gateway::Gateway;
use crate::ui::{self, Colors};
use future_css_gpui::components::{Text, TextRole, TextTone};
use future_css_gpui::{Contrast, Design, Palette, Scheme, Theme, Token};
use gpui_kit::prelude::*;
use gpui_kit::{App, ClickEvent, Context, Entity, Hsla, SharedString, Window, div, px};

pub fn render<T: 'static>(
    gateway: &Entity<Gateway>,
    window: &mut Window,
    cx: &mut Context<T>,
) -> gpui_kit::AnyElement {
    let settings = gateway.read(cx).settings().clone();
    let chosen = crate::theme::from_settings(&settings, window.appearance());
    let scheme = chosen.scheme();
    let mut designs = div().flex().flex_wrap().gap_3();
    for design in Design::ALL.iter().copied() {
        designs = designs.child(design_card(gateway, design, chosen, scheme, cx));
    }
    let mut palettes = div().flex().flex_wrap().gap_2();
    for palette in Palette::ALL.iter().copied() {
        palettes = palettes.child(palette_chip(gateway, palette, chosen, cx));
    }
    let schemes = segmented(
        gateway,
        "scheme",
        &[("System", "system"), ("Light", "light"), ("Dark", "dark")],
        settings.theme_scheme.as_str(),
        |settings, value| settings.theme_scheme = value.to_owned(),
        cx,
    );
    let contrast = segmented(
        gateway,
        "contrast",
        &[("Standard", "system"), ("High", "high")],
        if settings.theme_contrast == "high" {
            "high"
        } else {
            "system"
        },
        |settings, value| settings.theme_contrast = value.to_owned(),
        cx,
    );
    ui::page(
        "appearance-page",
        future_css_gpui::IconName::Sun,
        "Appearance",
        div(),
        div()
            .flex()
            .flex_col()
            .gap_5()
            .child(ui::card(
                "Light or dark",
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(ui::field_row("Scheme", schemes, cx))
                    .child(ui::field_row("Contrast", contrast, cx)),
                cx,
            ))
            .child(ui::card("Design", designs, cx))
            .child(ui::card(
                "Palette",
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(ui::muted(
                        "Each design has its own palette; pick another to recolor it.",
                        cx,
                    ))
                    .child(palettes),
                cx,
            )),
        cx,
    )
    .into_any_element()
}

fn design_card<T: 'static>(
    gateway: &Entity<Gateway>,
    design: Design,
    chosen: Theme,
    scheme: Scheme,
    cx: &mut Context<T>,
) -> gpui_kit::AnyElement {
    let c = Colors::of(cx);
    let preview = Theme::with_config(
        design,
        design.palette(),
        scheme,
        Contrast::Standard,
        future_css_gpui::Direction::Ltr,
    );
    let current = chosen.design() == design;
    let gateway = gateway.clone();
    div()
        .id(SharedString::from(format!("design-{}", design.as_str())))
        .w(px(200.))
        .flex()
        .flex_col()
        .gap_2()
        .p_2()
        .rounded_lg()
        .cursor_pointer()
        .border_2()
        .border_color(if current { c.accent } else { c.border_subtle })
        .hover(|card| card.bg(c.hover))
        .child(swatch(preview))
        .child(
            div()
                .flex()
                .flex_col()
                .child(Text::new(design.name()).role(TextRole::Label))
                .child(
                    Text::new(design.description())
                        .role(TextRole::Caption)
                        .tone(TextTone::Muted)
                        .line_clamp(3),
                ),
        )
        .on_click(move |_: &ClickEvent, _, cx: &mut App| {
            gateway.update(cx, |gateway, cx| {
                gateway.save_settings(
                    |settings| {
                        settings.theme_design = design.as_str().to_owned();
                        settings.theme_palette = None;
                    },
                    cx,
                );
            });
        })
        .into_any_element()
}

/// A small picture of a theme: canvas, chrome, a card and the accent.
fn swatch(theme: Theme) -> impl IntoElement {
    let color = |token| theme.color(token);
    let chrome = theme
        .theme_color(future_css_gpui::ThemeToken::MastheadBg)
        .unwrap_or_else(|| color(Token::ColorBgSurface));
    let feature = theme
        .theme_color(future_css_gpui::ThemeToken::ThemeFeatureBg)
        .unwrap_or_else(|| color(Token::ColorAccentBg));
    div()
        .h(px(72.))
        .rounded_md()
        .flex()
        .overflow_hidden()
        .border_1()
        .border_color(color(Token::ColorBorderSubtle))
        .bg(color(Token::ColorBgCanvas))
        .child(div().w(px(28.)).h_full().bg(chrome))
        .child(
            div()
                .flex_1()
                .p_2()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().h(px(18.)).rounded_sm().bg(feature))
                .child(
                    div()
                        .h(px(10.))
                        .w(px(80.))
                        .rounded_sm()
                        .bg(color(Token::ColorBgSurface))
                        .border_1()
                        .border_color(color(Token::ColorBorderSubtle)),
                )
                .child(
                    div()
                        .flex()
                        .gap_1()
                        .child(dot(color(Token::ColorAccentBg)))
                        .child(dot(color(Token::ColorSuccessBg)))
                        .child(dot(color(Token::ColorWarningBg)))
                        .child(dot(color(Token::ColorDangerBg))),
                ),
        )
}

fn dot(color: Hsla) -> impl IntoElement {
    div().size(px(10.)).rounded_full().bg(color)
}

fn palette_chip<T: 'static>(
    gateway: &Entity<Gateway>,
    palette: Palette,
    chosen: Theme,
    cx: &mut Context<T>,
) -> gpui_kit::AnyElement {
    let c = Colors::of(cx);
    let preview = Theme::with_config(
        chosen.design(),
        palette,
        chosen.scheme(),
        Contrast::Standard,
        future_css_gpui::Direction::Ltr,
    );
    let current = chosen.palette() == palette;
    let gateway = gateway.clone();
    div()
        .id(SharedString::from(format!("palette-{}", palette.as_str())))
        .flex()
        .items_center()
        .gap_2()
        .px_3()
        .h(px(32.))
        .rounded_full()
        .cursor_pointer()
        .border_2()
        .border_color(if current { c.accent } else { c.border_subtle })
        .hover(|chip| chip.bg(c.hover))
        .text_sm()
        .child(dot(preview.color(Token::ColorAccentBg)))
        .child(palette.name())
        .on_click(move |_: &ClickEvent, _, cx: &mut App| {
            gateway.update(cx, |gateway, cx| {
                gateway.save_settings(
                    |settings| settings.theme_palette = Some(palette.as_str().to_owned()),
                    cx,
                );
            });
        })
        .into_any_element()
}

/// A row of choices, one of them current.
pub fn segmented<T: 'static>(
    gateway: &Entity<Gateway>,
    id: &'static str,
    options: &[(&'static str, &'static str)],
    current: &str,
    set: fn(&mut a206_core::Settings, &str),
    cx: &mut Context<T>,
) -> gpui_kit::AnyElement {
    let c = Colors::of(cx);
    let mut row = div()
        .flex()
        .p_0p5()
        .gap_0p5()
        .rounded_md()
        .bg(c.subtle)
        .w_auto();
    for (label, value) in options.iter().copied() {
        let selected = value == current;
        let gateway = gateway.clone();
        row = row.child(
            div()
                .id(SharedString::from(format!("{id}-{value}")))
                .px_3()
                .h(px(28.))
                .flex()
                .items_center()
                .rounded_sm()
                .cursor_pointer()
                .text_sm()
                .when(selected, |b| b.bg(c.surface).text_color(c.text).shadow_sm())
                .when(!selected, |b| {
                    b.text_color(c.muted).hover(|b| b.text_color(c.text))
                })
                .child(label)
                .on_click(move |_: &ClickEvent, _, cx: &mut App| {
                    gateway.update(cx, |gateway, cx| {
                        gateway.save_settings(|s| set(s, value), cx)
                    });
                }),
        );
    }
    div().flex().child(row).into_any_element()
}
