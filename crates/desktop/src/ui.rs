//! Small building blocks every page shares: the theme's colors by role, the
//! page header and frame, and labelled rows.
use crate::dialogs;
use crate::layout::{self, Column, Framed};
use a206_core::ErrorReport;
pub use a206_core::words::Tone;
use future_css_gpui::components::{
    Button, ButtonSize, ButtonVariant, Heading, Icon, IconButton, IconSize, Text, TextRole,
    TextTone,
};
use future_css_gpui::{ActiveTheme as _, HeadingLevel, IconName, ThemeToken, Token};
use gpui_kit::assets::IconName as KitIcon;
use gpui_kit::component::button::{
    Button as KitButton, ButtonVariant as KitButtonVariant, ButtonVariants as _,
};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Enter, IndentInline, OutdentInline, Position, TextareaState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenu, PopupMenuItem};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::text::TextView;
use gpui_kit::component::{Disableable, Sizable, WindowExt};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, BoxShadow, ClickEvent, ClipboardItem, Context, Div, Entity, Focusable, Hsla,
    Role, SharedString, Stateful, Window, div, px,
};
use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

/// The theme's colors by the role they play in this app.
#[derive(Debug, Clone, Copy)]
pub struct Colors {
    pub canvas: Hsla,
    pub surface: Hsla,
    pub subtle: Hsla,
    pub sunken: Hsla,
    pub hover: Hsla,
    pub text: Hsla,
    pub muted: Hsla,
    pub subtle_text: Hsla,
    pub border: Hsla,
    pub border_subtle: Hsla,
    pub accent: Hsla,
    pub accent_text: Hsla,
    pub accent_subtle: Hsla,
    pub success: Hsla,
    pub success_text: Hsla,
    pub success_subtle: Hsla,
    pub warning: Hsla,
    pub on_warning: Hsla,
    pub warning_text: Hsla,
    pub warning_subtle: Hsla,
    pub danger: Hsla,
    pub danger_text: Hsla,
    pub danger_subtle: Hsla,
    pub info: Hsla,
    pub on_info: Hsla,
    pub info_text: Hsla,
    pub info_subtle: Hsla,
    /// The design's chrome: the rail and title bars.
    pub chrome: Hsla,
    pub chrome_text: Hsla,
    pub chrome_muted: Hsla,
    pub chrome_hover: Hsla,
    pub nav_selected: Hsla,
    pub nav_selected_text: Hsla,
    /// The design's feature surface, the most strongly themed one.
    pub feature: Hsla,
    pub feature_text: Hsla,
    pub card: Hsla,
    pub card_border: Hsla,
    pub composer: Hsla,
}

impl Colors {
    pub fn of(cx: &App) -> Self {
        let theme = cx.fc_theme();
        let c = |token| theme.color(token);
        let t = |token, fallback| theme.theme_color(token).unwrap_or(fallback);
        let surface = c(Token::ColorBgSurface);
        let text = c(Token::ColorTextDefault);
        let muted = c(Token::ColorTextMuted);
        let accent = c(Token::ColorAccentBg);
        let on_accent = c(Token::ColorTextOnAccent);
        Self {
            canvas: c(Token::ColorBgCanvas),
            surface,
            subtle: c(Token::ColorBgSubtle),
            sunken: c(Token::ColorBgSunken),
            // A tint over whatever is beneath: the palettes' own hover fill is
            // a solid gray that hides a card's color.
            hover: text.opacity(0.08),
            text,
            muted,
            subtle_text: c(Token::ColorTextSubtle),
            border: c(Token::ColorBorderDefault),
            border_subtle: c(Token::ColorBorderSubtle),
            accent,
            accent_text: c(Token::ColorAccentText),
            accent_subtle: c(Token::ColorAccentBgSubtle),
            success: c(Token::ColorSuccessBg),
            success_text: c(Token::ColorSuccessText),
            success_subtle: c(Token::ColorSuccessBgSubtle),
            warning: c(Token::ColorWarningBg),
            on_warning: c(Token::ColorTextOnWarning),
            warning_text: c(Token::ColorWarningText),
            warning_subtle: c(Token::ColorWarningBgSubtle),
            danger: c(Token::ColorDangerBg),
            danger_text: c(Token::ColorDangerText),
            danger_subtle: c(Token::ColorDangerBgSubtle),
            info: c(Token::ColorInfoBg),
            on_info: c(Token::ColorTextOnInfo),
            info_text: c(Token::ColorInfoText),
            info_subtle: c(Token::ColorInfoBgSubtle),
            chrome: t(ThemeToken::MastheadBg, surface),
            chrome_text: t(ThemeToken::MastheadFg, text),
            chrome_muted: t(ThemeToken::MastheadMuted, muted),
            chrome_hover: t(
                ThemeToken::MastheadInteractionBg,
                c(Token::ColorSubtleHoverBg),
            ),
            nav_selected: t(ThemeToken::NavSelectedBg, c(Token::ColorAccentBgSubtle)),
            nav_selected_text: t(ThemeToken::NavSelectedFg, c(Token::ColorAccentText)),
            feature: t(ThemeToken::ThemeFeatureBg, accent),
            feature_text: t(ThemeToken::ThemeFeatureFg, on_accent),
            card: t(ThemeToken::CardBg, surface),
            card_border: t(ThemeToken::CardBorder, c(Token::ColorBorderSubtle)),
            composer: t(ThemeToken::ComposerBg, surface),
        }
    }
}

/// Something a click acts on that is no button to look at: a row, a card or
/// a tab.
pub trait Pressable {
    /// Let the keyboard reach it and click it with Space or Enter as the
    /// mouse can, with a ring around it while the keyboard is there.
    fn pressable(self, cx: &App) -> Self;
}

impl Pressable for Stateful<Div> {
    fn pressable(self, cx: &App) -> Self {
        // Inside its edges, so that a list that scrolls cuts nothing off, and
        // in two colors, so that it shows on any fill.
        let line = |token, width| {
            BoxShadow::new(px(0.), px(0.), cx.fc_theme().color(token))
                .spread_radius(px(width))
                .inset()
        };
        let ring = vec![
            line(Token::ColorFocusRingOffset, 3.),
            line(Token::ColorFocusRing, 2.),
        ];
        self.cursor_pointer()
            .role(Role::Button)
            .tab_index(0)
            .focus_visible(|it| it.shadow(ring))
    }
}

/// The colors a [`Tone`] has in this app.
pub trait Shades {
    /// Its text on the page.
    fn text(self, c: &Colors) -> Hsla;
    /// Its subtle fill.
    fn subtle(self, c: &Colors) -> Hsla;
    /// Its strong fill.
    fn fill(self, c: &Colors) -> Hsla;
}

impl Shades for Tone {
    fn text(self, c: &Colors) -> Hsla {
        match self {
            Self::Neutral => c.muted,
            Self::Accent => c.accent_text,
            Self::Success => c.success_text,
            Self::Warning => c.warning_text,
            Self::Danger => c.danger_text,
            Self::Info => c.info_text,
        }
    }
    fn subtle(self, c: &Colors) -> Hsla {
        match self {
            Self::Neutral => c.subtle,
            Self::Accent => c.accent_subtle,
            Self::Success => c.success_subtle,
            Self::Warning => c.warning_subtle,
            Self::Danger => c.danger_subtle,
            Self::Info => c.info_subtle,
        }
    }
    fn fill(self, c: &Colors) -> Hsla {
        match self {
            Self::Neutral => c.muted,
            Self::Accent => c.accent,
            Self::Success => c.success,
            Self::Warning => c.warning,
            Self::Danger => c.danger,
            Self::Info => c.info,
        }
    }
}

/// A small pill with a dot: a status said in color and words.
pub fn status_pill(label: impl Into<SharedString>, tone: Tone, cx: &App) -> Div {
    let c = Colors::of(cx);
    div()
        .flex()
        .items_center()
        .gap_1p5()
        .px_2()
        .py_0p5()
        .rounded_full()
        .bg(tone.subtle(&c))
        .text_color(tone.text(&c))
        .text_xs()
        .child(div().size(px(7.)).rounded_full().bg(tone.fill(&c)))
        .child(label.into())
}

/// The one header of a page: its icon, its name, and its actions.
pub fn page_header(
    icon: IconName,
    title: impl Into<SharedString>,
    actions: impl IntoElement,
    cx: &App,
) -> Div {
    let c = Colors::of(cx);
    let title: SharedString = title.into();
    div()
        .flex()
        .items_center()
        .gap_3()
        .px_5()
        .h(px(52.))
        .flex_none()
        .border_b_1()
        .border_color(c.border_subtle)
        .bg(c.surface)
        .child(
            Icon::new(SharedString::from(format!("page-icon-{title}")), icon)
                .size(IconSize::Md)
                .color(c.accent_text)
                .decorative(),
        )
        .child(
            div().flex_1().min_w_0().child(
                Heading::new("page-title", HeadingLevel::H1, title)
                    .role(TextRole::Heading5)
                    .truncate(true),
            ),
        )
        .child(div().flex().items_center().gap_2().child(actions))
}

/// A page: its header above a scrolling body.
pub fn page(
    id: &'static str,
    icon: IconName,
    title: impl Into<SharedString>,
    actions: impl IntoElement,
    body: impl IntoElement,
    cx: &App,
) -> Div {
    let c = Colors::of(cx);
    div()
        .flex()
        .flex_col()
        .size_full()
        .bg(c.canvas)
        .child(page_header(icon, title, actions, cx))
        .child(
            div()
                .id(id)
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(div().p_5().flex().flex_col().gap_4().child(body)),
        )
}

/// A titled group of rows on a card.
pub fn card(title: impl Into<SharedString>, body: impl IntoElement, cx: &App) -> Div {
    card_with(title, None, body, cx)
}

/// Like [`card`], with `action` at the end of its title.
pub fn card_with(
    title: impl Into<SharedString>,
    action: Option<AnyElement>,
    body: impl IntoElement,
    cx: &App,
) -> Div {
    let c = Colors::of(cx);
    div()
        .flex()
        .flex_col()
        .rounded_lg()
        .border_1()
        .border_color(c.card_border)
        .bg(c.card)
        .child(
            div()
                .flex()
                .items_center()
                .px_4()
                .pt_3()
                .pb_2()
                .child(
                    div().flex_1().child(
                        Text::new(title.into())
                            .role(TextRole::Overline)
                            .tone(TextTone::Muted),
                    ),
                )
                .children(action),
        )
        .child(div().px_4().pb_3().flex().flex_col().gap_2().child(body))
}

/// A label and its value on one line.
pub fn field_row(label: impl Into<SharedString>, value: impl IntoElement, cx: &App) -> Div {
    let c = Colors::of(cx);
    div()
        .flex()
        .items_center()
        .gap_4()
        .min_h(px(32.))
        .child(
            div()
                .w(px(180.))
                .flex_none()
                .text_sm()
                .text_color(c.muted)
                .child(label.into()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .text_sm()
                .child(value),
        )
}

/// A small label in color, without a dot: a kind, a priority, a count.
pub fn chip(label: impl Into<SharedString>, tone: Tone, cx: &App) -> Div {
    let c = Colors::of(cx);
    div()
        .flex_none()
        .px_1p5()
        .rounded_md()
        .bg(tone.subtle(&c))
        .text_color(tone.text(&c))
        .text_xs()
        .child(label.into())
}

/// A small button with an action of its own.
pub fn button(
    id: impl std::fmt::Display,
    label: impl Into<SharedString>,
    variant: ButtonVariant,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let label = label.into();
    marked(
        label.clone(),
        Button::new(SharedString::from(format!("{label}-{id}")), label)
            .variant(variant)
            .size(ButtonSize::Sm)
            .disabled(!enabled)
            .on_click(on_click),
    )
}

/// `control` where tests find it by `label`.
pub fn marked(label: impl Into<String>, control: impl IntoElement) -> AnyElement {
    let label = label.into();
    div()
        .flex_none()
        .debug_selector(move || label)
        .child(control)
        .into_any_element()
}

/// Like [`marked`], as wide as there is room for.
pub fn filled(label: impl Into<String>, control: impl IntoElement) -> AnyElement {
    let label = label.into();
    div()
        .w_full()
        .debug_selector(move || label)
        .child(control)
        .into_any_element()
}

/// A menu button that shows the choice in force and offers the others.
/// `what` names it for tests and assistive technology.
pub fn choice<T: Clone + PartialEq + 'static>(
    what: impl Into<SharedString>,
    current: &T,
    options: Vec<(T, SharedString)>,
    on_pick: impl Fn(T, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let label = options
        .iter()
        .find(|(option, _)| option == current)
        .map_or_else(|| SharedString::from("Choose"), |(_, label)| label.clone());
    let (what, current) = (what.into(), current.clone());
    let on_pick = Rc::new(on_pick);
    marked(
        what.clone(),
        KitButton::new(what.clone())
            .outline()
            .small()
            .label(label)
            .accessibility_label(what)
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for (option, label) in &options {
                    let (picked, on_pick) = (option.clone(), on_pick.clone());
                    menu = menu.item(
                        menu_item(label.clone())
                            .checked(*option == current)
                            .on_click(move |_, window, cx| on_pick(picked.clone(), window, cx)),
                    );
                }
                menu.max_h(px(360.)).scrollable(true)
            }),
    )
}

/// A menu button for choosing any number of `options`. It shows how many
/// are chosen, or `none`; picking an option takes it in or out.
pub fn several<T: Clone + Ord + 'static>(
    what: &'static str,
    none: &'static str,
    chosen: &BTreeSet<T>,
    options: Vec<(T, SharedString)>,
    on_change: impl Fn(BTreeSet<T>, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let label = match chosen.len() {
        0 => SharedString::from(none),
        1 => options
            .iter()
            .find(|(option, _)| chosen.contains(option))
            .map_or_else(|| "1 chosen".into(), |(_, label)| label.clone()),
        n => format!("{n} chosen").into(),
    };
    let chosen = chosen.clone();
    let on_change = Rc::new(on_change);
    marked(
        what,
        KitButton::new(what)
            .outline()
            .small()
            .label(label)
            .accessibility_label(what)
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for (option, label) in &options {
                    let taken = chosen.contains(option);
                    let mut next = chosen.clone();
                    if !next.remove(option) {
                        next.insert(option.clone());
                    }
                    let on_change = on_change.clone();
                    menu = menu.item(
                        menu_item(label.clone())
                            .checked(taken)
                            .on_click(move |_, window, cx| on_change(next.clone(), window, cx)),
                    );
                }
                menu.max_h(px(360.)).scrollable(true)
            }),
    )
}

/// A button that opens a menu of what to do, beside plain [`button`]s.
pub fn act_menu(
    label: &'static str,
    primary: bool,
    enabled: bool,
    cx: &App,
    entries: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
) -> AnyElement {
    let button = KitButton::new(label)
        .accessibility_label(label)
        // The size of the other buttons' text.
        .child(div().text_xs().child(label))
        .dropdown_caret(true)
        .disabled(!enabled);
    let button = if primary {
        let palette = ButtonVariant::Primary.palette(cx.fc_theme());
        button.primary().border_1().border_color(palette.border)
    } else {
        button.outline()
    };
    marked(label, button.dropdown_menu(entries))
}

/// The button that reads again what other programs may have changed.
pub fn refresh(on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> AnyElement {
    reload("Refresh", true, on_click)
}

/// Like [`refresh`], for one part of a view, which `label` names.
pub fn reload(
    label: &'static str,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    marked(
        label,
        IconButton::new(label, IconName::Refresh, name(label))
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::Sm)
            .disabled(!enabled)
            .on_click(on_click),
    )
}

/// The "…" button for what is done less often. `name` is what tests find it
/// by, where a page has several.
pub fn more(
    name: impl Into<SharedString>,
    enabled: bool,
    entries: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
) -> AnyElement {
    let name = name.into();
    marked(
        name.clone(),
        KitButton::new(name)
            .ghost()
            .small()
            .icon(KitIcon::Ellipsis)
            .accessibility_label("More")
            .disabled(!enabled)
            .dropdown_menu(entries),
    )
}

/// A menu entry tests find by its label.
pub fn menu_item(label: impl Into<SharedString>) -> PopupMenuItem {
    let label = label.into();
    let name = label.clone();
    PopupMenuItem::element(move |_, _| {
        let selector = format!("menu:{label}");
        div().debug_selector(move || selector).child(label.clone())
    })
    .accessibility_label(name)
}

/// A box for each of `options`, ticked while it is one of `chosen`. `scope`
/// tells apart two such lists in one view.
pub fn checks<T: Copy + Ord + 'static>(
    scope: &'static str,
    options: impl IntoIterator<Item = (T, impl Into<SharedString>)>,
    chosen: &BTreeSet<T>,
    on_change: impl Fn(T, bool, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let on_change = Rc::new(on_change);
    let mut grid = div().flex().flex_wrap().gap_x_4().gap_y_1p5();
    for (option, label) in options {
        let (label, on_change) = (label.into(), on_change.clone());
        let ticked = Checkbox::new(SharedString::from(format!("{scope}-{label}")))
            .label(label.clone())
            .checked(chosen.contains(&option))
            .on_click(move |on, window, cx| on_change(option, *on, window, cx));
        grid = grid.child(
            div()
                .w(px(230.))
                .child(marked(format!("{scope}: {label}"), ticked)),
        );
    }
    grid.into_any_element()
}

/// A box that is ticked or not, with its label.
pub fn check(
    label: &'static str,
    checked: bool,
    on_change: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> AnyElement {
    marked(
        label,
        Checkbox::new(label)
            .label(label)
            .checked(checked)
            .on_click(on_change),
    )
}

/// A switch that takes effect at once. `what` it turns on and off is said
/// beside it, or by the row it is in.
pub fn switch(
    what: impl Into<SharedString>,
    on: bool,
    enabled: bool,
    on_change: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let what = what.into();
    marked(
        what.clone(),
        Switch::new(what.clone())
            .small()
            .accessibility_label(what)
            .checked(on)
            .disabled(!enabled)
            .on_change(on_change),
    )
}

/// A control in a row that leads somewhere, with a click of its own.
pub fn apart(id: impl Into<SharedString>, control: impl IntoElement) -> AnyElement {
    div()
        .id(id.into())
        .flex_none()
        .on_click(|_, _, cx| cx.stop_propagation())
        .child(control)
        .into_any_element()
}

/// A row of choices, one of them in force.
pub fn segmented<T: Copy + PartialEq + 'static>(
    id: &'static str,
    current: T,
    options: &[(T, &'static str)],
    on_pick: impl Fn(T, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let c = Colors::of(cx);
    let on_pick = Rc::new(on_pick);
    let mut row = div().flex().p_0p5().gap_0p5().rounded_md().bg(c.subtle);
    for (option, label) in options.iter().copied() {
        let selected = option == current;
        let on_pick = on_pick.clone();
        row = row.child(
            div()
                .id(SharedString::from(format!("{id}-{label}")))
                .debug_selector(|| label.to_owned())
                .px_3()
                .h(px(28.))
                .flex()
                .items_center()
                .rounded_sm()
                .border_1()
                .border_color(gpui_kit::transparent_black())
                .pressable(cx)
                .aria_toggled(selected.into())
                .text_sm()
                .when(selected, |b| {
                    b.bg(c.accent_subtle)
                        .border_color(c.accent)
                        .text_color(c.accent_text)
                })
                .when(!selected, |b| {
                    b.text_color(c.muted).hover(|b| b.text_color(c.text))
                })
                .child(label)
                .on_click(move |_: &ClickEvent, window, cx| on_pick(option, window, cx)),
        );
    }
    div().flex().flex_none().child(row).into_any_element()
}

/// A row that leads somewhere when clicked: an icon, a title, what it says
/// beside it, and controls at its end.
pub fn row(id: impl Into<SharedString>, cx: &App) -> Stateful<Div> {
    let c = Colors::of(cx);
    div()
        .id(id.into())
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .min_h(px(34.))
        .rounded_md()
        .text_sm()
        .hover(|row| row.bg(c.hover))
}

/// The pane beside a page that lists what the page can show: its name and
/// `action` above `tools`, and the rows under them.
pub fn list_pane(
    column: Column,
    action: Option<AnyElement>,
    tools: Option<AnyElement>,
    rows: impl IntoElement,
    cx: &App,
) -> Framed {
    let c = Colors::of(cx);
    let pane = div()
        .flex()
        .flex_col()
        .size_full()
        .bg(c.surface)
        .border_r_1()
        .border_color(c.border_subtle)
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .h(px(52.))
                .flex_none()
                .border_b_1()
                .border_color(c.border_subtle)
                .child(
                    div()
                        .flex_1()
                        .child(Text::new(column.title()).role(TextRole::Heading5)),
                )
                .children(action),
        )
        .children(tools)
        .child(
            div()
                .id("list")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(rows),
        );
    layout::column(column, pane)
}

/// A row of a list pane; `current` is the one the page shows.
pub fn list_row(id: impl Into<SharedString>, current: bool, cx: &App) -> Stateful<Div> {
    let c = Colors::of(cx);
    div()
        .id(id.into())
        .flex()
        .items_center()
        .gap_2()
        .mx_1()
        .px_2()
        .h(px(32.))
        .rounded_md()
        .pressable(cx)
        .text_sm()
        .when(current, |row| {
            row.bg(c.nav_selected).text_color(c.nav_selected_text)
        })
        .when(!current, |row| row.hover(|row| row.bg(c.hover)))
}

/// What the rows under it in a list pane are.
pub fn list_heading(label: impl Into<SharedString>) -> Div {
    div().px_3().pt_3().pb_1().child(
        Text::new(label.into())
            .role(TextRole::Overline)
            .tone(TextTone::Muted),
    )
}

/// The part of a row that takes the room left and never wraps.
pub fn clipped(text: impl Into<SharedString>) -> Div {
    div().flex_1().min_w_0().truncate().child(text.into())
}

/// A detail in small muted text.
pub fn small(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_xs()
        .text_color(Colors::of(cx).muted)
        .child(text.into())
}

/// A fact with its label above it, for a narrow column.
pub fn fact(label: impl Into<SharedString>, value: impl IntoElement, cx: &App) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_0p5()
        .text_sm()
        .child(small(label, cx))
        .child(value)
}

/// Small labels in color, wrapping where they must.
pub fn chips(labels: impl IntoIterator<Item = SharedString>, tone: Tone, cx: &App) -> Div {
    div()
        .flex()
        .flex_wrap()
        .gap_1()
        .children(labels.into_iter().map(|label| chip(label, tone, cx)))
}

/// Escape CommonMark punctuation so plain diagnostic text renders verbatim
/// inside a selectable [`TextView::markdown`].
pub fn escape_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' | '`' | '*' | '_' | '{' | '}' | '[' | ']' | '(' | ')' | '#' | '+' | '-' | '.'
            | '!' | '~' | '>' | '<' | '|' => {
                out.push('\\');
                out.push(ch);
            }
            '\n' => out.push_str("  \n"),
            other => out.push(other),
        }
    }
    out
}

/// A failure where it happened, with what was not done. Selectable and
/// copyable with one click so users can report or inspect the full error.
pub fn problem(what: &str, report: &ErrorReport, cx: &App) -> Div {
    let c = Colors::of(cx);
    let full = format!("{what}: {report:#}");
    let mut hasher = DefaultHasher::new();
    full.hash(&mut hasher);
    let hash = hasher.finish();
    let copy_text = full.clone();
    div()
        .flex()
        .items_start()
        .gap_2()
        .px_3()
        .py_2()
        .rounded_md()
        .bg(c.danger_subtle)
        .text_color(c.danger_text)
        .text_sm()
        .child(
            div().flex_1().min_w_0().child(
                TextView::markdown(
                    SharedString::from(format!("problem-text-{hash:x}")),
                    escape_markdown(&full),
                )
                .selectable(true)
                .text_color(c.danger_text),
            ),
        )
        .child(marked(
            "Copy error",
            IconButton::new(
                SharedString::from(format!("problem-copy-{hash:x}")),
                IconName::Copy,
                name("Copy error"),
            )
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::Sm)
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
            }),
        ))
}

/// Text in the muted tone.
pub fn muted(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_sm()
        .text_color(Colors::of(cx).muted)
        .child(text.into())
}

/// `text` as it was written, on its own ground.
pub fn code(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .px_3()
        .py_2()
        .rounded_md()
        .bg(Colors::of(cx).subtle)
        .text_xs()
        .font_family(mono(cx))
        .child(text.into())
}

/// The theme's fixed-width font.
pub fn mono(cx: &App) -> SharedString {
    gpui_kit::component::Theme::global(cx)
        .mono_font_family
        .clone()
}

/// Have `field` hold `text`, and go on at its end where the user writes in it.
pub fn write(
    field: &mut TextareaState,
    text: String,
    window: &mut Window,
    cx: &mut Context<TextareaState>,
) {
    let line = text.matches('\n').count();
    field.set_value(text, window, cx);
    if field.focus_handle(cx).is_focused(window) {
        let end = Position::new(u32::try_from(line).unwrap_or(u32::MAX), u32::MAX);
        field.set_cursor_position(end, window, cx);
    }
}

/// A frame for a text field of several lines. Enter ends there, so it
/// neither adds a line to a field it just sent nor confirms a dialog around
/// it, and Tab goes on to the next control as from any other field.
pub fn text_frame() -> Div {
    div()
        .on_action(|_: &Enter, _, _| {})
        .capture_action(|_: &IndentInline, window, cx| {
            window.focus_next(cx);
            cx.stop_propagation();
        })
        .capture_action(|_: &OutdentInline, window, cx| {
            window.focus_prev(cx);
            cx.stop_propagation();
        })
}

/// The steps of a task done one after another, `at` the one shown.
pub fn steps(labels: &[&'static str], at: usize, cx: &App) -> Div {
    let c = Colors::of(cx);
    let mut row = div().flex().items_center().gap_2().text_xs();
    for (n, label) in labels.iter().enumerate() {
        let tone = match n.cmp(&at) {
            Ordering::Less => Tone::Success,
            Ordering::Equal => Tone::Accent,
            Ordering::Greater => Tone::Neutral,
        };
        let dot = div()
            .flex()
            .items_center()
            .justify_center()
            .size(px(20.))
            .rounded_full()
            .bg(tone.subtle(&c))
            .text_color(tone.text(&c))
            .child(SharedString::from((n + 1).to_string()));
        let text = if n == at { c.text } else { c.muted };
        row = row
            .when(n > 0, |row| {
                row.child(div().w(px(20.)).h(px(1.)).bg(c.border_subtle))
            })
            .child(dot)
            .child(div().text_color(text).child(*label));
    }
    row
}

/// Open a dialog that shows `view` and has no one thing to confirm: without a
/// field to start in, Enter does nothing until the user moves to a control.
/// The title follows what is shown.
pub fn show(
    title: impl Fn(&App) -> SharedString + 'static,
    width: f32,
    view: Entity<impl Render>,
    window: &mut Window,
    cx: &mut App,
) {
    dialogs::open(window, cx, move |dialog, _, cx| {
        dialog
            .title(title(cx))
            .w(px(width))
            .on_ok(|_, _, _| false)
            .child(view.clone())
    });
}

/// Ask before `act`, which cannot be taken back. `verb` names the button
/// that does it; Escape and Cancel do nothing, and Enter cancels.
pub fn confirm(
    title: impl Into<SharedString>,
    consequence: impl Into<SharedString>,
    verb: &'static str,
    window: &mut Window,
    cx: &mut App,
    act: impl Fn(&mut Window, &mut App) + 'static,
) {
    let (title, consequence, act) = (title.into(), consequence.into(), Rc::new(act));
    window.open_alert_dialog(cx, move |dialog, _, _| {
        let act = act.clone();
        dialog
            .title(title.clone())
            .description(consequence.clone())
            .confirm()
            .ok_text(verb)
            .ok_variant(KitButtonVariant::Danger)
            .on_ok(move |_, window, cx| {
                act(window, cx);
                true
            })
    });
}

/// The time now, in seconds since the Unix epoch.
pub fn now() -> u64 {
    a206_core::now_millis() / 1000
}

/// `n` and the word for that many of it.
pub fn count(n: usize, one: &str, many: &str) -> String {
    a206_core::words::plural(n, one, many)
}

/// How long ago `at` was, in seconds since the Unix epoch, in short words.
pub fn ago(at: u64) -> String {
    let seconds = now().saturating_sub(at);
    match seconds {
        0..=59 => "just now".to_owned(),
        60..=3599 => format!("{} min ago", seconds / 60),
        3600..=86_399 => format!("{} h ago", seconds / 3600),
        _ => format!("{} d ago", seconds / 86_400),
    }
}

/// How long until `at`, in seconds since the Unix epoch, in short words.
pub fn until(at: u64) -> String {
    let seconds = at.saturating_sub(now());
    match seconds {
        0..=59 => "now".to_owned(),
        60..=3599 => format!("in {} min", seconds / 60),
        3600..=86_399 => format!("in {} h", seconds / 3600),
        _ => format!("in {} d", seconds / 86_400),
    }
}

/// An accessible name for `text`, which callers pass non-empty; an empty one
/// falls back to a generic name rather than failing.
pub fn name(text: &str) -> future_css_gpui::AccessibleName {
    future_css_gpui::AccessibleName::try_from(text)
        .unwrap_or_else(|_| future_css_gpui::AccessibleName::from_checked_literal("Item"))
}
