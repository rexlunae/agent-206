//! The future-css theme the gateway's settings choose, applied to both
//! component sets the window draws with: future-css-gpui's own, and
//! gpui-component's text fields, dialogs, menus and lists, whose colors are
//! taken from the same tokens so every surface follows the design.
use a206_core::Settings;
use future_css_gpui::components::ButtonVariant;
use future_css_gpui::{Contrast, Design, Palette, Scheme, Theme, Token};
use gpui_kit::component::highlighter::{HighlightTheme, SyntaxColors};
use gpui_kit::component::{Theme as KitTheme, ThemeMode};
use gpui_kit::{App, Hsla, Window, WindowAppearance};
use std::sync::Arc;

/// The four saved theme fields, to notice when a save changed them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Saved {
    design: String,
    palette: Option<String>,
    scheme: String,
    contrast: String,
}

impl Saved {
    pub fn of(settings: &Settings) -> Self {
        Self {
            design: settings.theme_design.clone(),
            palette: settings.theme_palette.clone(),
            scheme: settings.theme_scheme.clone(),
            contrast: settings.theme_contrast.clone(),
        }
    }
}

/// The scheme the settings choose; "system" follows the window.
pub fn scheme(saved: &str, appearance: WindowAppearance) -> Scheme {
    match saved {
        "light" => Scheme::Light,
        "dark" => Scheme::Dark,
        _ => match appearance {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Scheme::Dark,
            WindowAppearance::Light | WindowAppearance::VibrantLight => Scheme::Light,
        },
    }
}

/// The future-css theme `settings` choose, as the web client reads them:
/// an unknown design is Helix, and a design without a saved palette draws its
/// own.
pub fn from_settings(settings: &Settings, appearance: WindowAppearance) -> Theme {
    let design = Design::from_attribute(&settings.theme_design).unwrap_or(Design::Helix);
    let palette = settings
        .theme_palette
        .as_deref()
        .and_then(Palette::from_attribute)
        .unwrap_or_else(|| design.palette());
    let contrast = if settings.theme_contrast == "high" {
        Contrast::High
    } else {
        Contrast::Standard
    };
    Theme::with_config(
        design,
        palette,
        scheme(&settings.theme_scheme, appearance),
        contrast,
        future_css_gpui::Direction::Ltr,
    )
}

/// Install `theme` for future-css-gpui and restate it for gpui-component.
pub fn apply(theme: Theme, window: Option<&mut Window>, cx: &mut App) {
    Theme::install_with(cx, theme);
    let mode = match theme.scheme() {
        Scheme::Dark => ThemeMode::Dark,
        _ => ThemeMode::Light,
    };
    KitTheme::change(mode, window, cx);
    let c = |token| theme.color(token);
    let radius = theme
        .length(Token::RadiusMd)
        .map(|length| length.to_pixels(gpui_kit::rems(1.).to_pixels(gpui_kit::px(16.))));
    let radius_lg = theme
        .length(Token::RadiusLg)
        .map(|length| length.to_pixels(gpui_kit::rems(1.).to_pixels(gpui_kit::px(16.))));
    // Text in a family that is not installed would silently be drawn in the
    // system's first font, code included.
    let installed = |token| {
        let family = theme.font_family(token)?;
        is_installed(&family, cx).then_some(family)
    };
    let font = installed(Token::FontFamilySans);
    let mono = installed(Token::FontFamilyMono);
    KitTheme::update(cx, |kit| {
        if let Some(radius) = radius {
            kit.radius = radius;
        }
        if let Some(radius) = radius_lg {
            kit.radius_lg = radius;
        }
        if let Some(font) = font {
            kit.font_family = font;
        }
        if let Some(mono) = mono {
            kit.mono_font_family = mono;
        }
        let k = &mut kit.colors;
        let canvas = c(Token::ColorBgCanvas);
        let surface = c(Token::ColorBgSurface);
        let raised = c(Token::ColorBgRaised);
        let subtle = c(Token::ColorBgSubtle);
        let muted = c(Token::ColorBgMuted);
        let text = c(Token::ColorTextDefault);
        let text_muted = c(Token::ColorTextMuted);
        let border = c(Token::ColorBorderDefault);
        let border_subtle = c(Token::ColorBorderSubtle);
        let accent = c(Token::ColorAccentBg);
        let accent_hover = c(Token::ColorAccentBgHover);
        let accent_active = c(Token::ColorAccentBgActive);
        let accent_subtle = c(Token::ColorAccentBgSubtle);
        let accent_text = c(Token::ColorAccentText);
        let on_accent = c(Token::ColorTextOnAccent);
        // The palettes' own hover fill is a solid gray, stronger than a menu or
        // a word of code should be.
        let hover = accent_subtle;
        let selected = c(Token::ColorSelectedBg);

        k.background = canvas;
        k.foreground = text;
        k.border = border;
        k.input = border;
        k.ring = c(Token::ColorFocusRing);
        k.caret = text;
        k.selection = with_alpha(accent, 0.3);
        k.muted = subtle;
        k.muted_foreground = text_muted;
        k.accent = hover;
        k.accent_foreground = text;
        k.popover = raised;
        k.popover_foreground = text;
        // A dark wash in both schemes: the inverse of a dark page is light, and
        // would turn the dimmed page to fog.
        let wash = match theme.scheme() {
            Scheme::Dark => c(Token::ColorBgSunken),
            _ => c(Token::ColorBgInverse),
        };
        k.overlay = with_alpha(wash, 0.5);
        k.window_border = border;
        k.drag_border = accent;
        k.drop_target = with_alpha(accent, 0.15);
        k.link = accent_text;
        k.link_hover = accent_text;
        k.link_active = accent_text;

        k.primary = accent;
        k.primary_hover = accent_hover;
        k.primary_active = accent_active;
        k.primary_foreground = on_accent;
        k.secondary = subtle;
        k.secondary_hover = hover;
        k.secondary_active = muted;
        k.secondary_foreground = text;

        k.button = surface;
        k.button_hover = hover;
        k.button_active = muted;
        k.button_foreground = text;
        // A button that opens a menu looks like one that acts.
        let primary = ButtonVariant::Primary.palette(theme);
        k.button_primary = primary.bg;
        k.button_primary_hover = primary.hover_bg;
        k.button_primary_active = primary.active_bg;
        k.button_primary_foreground = primary.fg;
        k.button_secondary = subtle;
        k.button_secondary_hover = hover;
        k.button_secondary_active = muted;
        k.button_secondary_foreground = text;

        let tone = |bg, hover, active, fg| (bg, hover, active, fg);
        let (danger, danger_hover, danger_active, on_danger) = tone(
            c(Token::ColorDangerBg),
            c(Token::ColorDangerBgHover),
            c(Token::ColorDangerBgActive),
            c(Token::ColorTextOnDanger),
        );
        k.danger = danger;
        k.danger_hover = danger_hover;
        k.danger_active = danger_active;
        k.danger_foreground = on_danger;
        k.button_danger = danger;
        k.button_danger_hover = danger_hover;
        k.button_danger_active = danger_active;
        k.button_danger_foreground = on_danger;
        k.success = c(Token::ColorSuccessBg);
        k.success_hover = c(Token::ColorSuccessBgHover);
        k.success_active = c(Token::ColorSuccessBgActive);
        k.success_foreground = c(Token::ColorTextOnSuccess);
        k.button_success = k.success;
        k.button_success_hover = k.success_hover;
        k.button_success_active = k.success_active;
        k.button_success_foreground = k.success_foreground;
        k.warning = c(Token::ColorWarningBg);
        k.warning_hover = c(Token::ColorWarningBgHover);
        k.warning_active = c(Token::ColorWarningBgActive);
        k.warning_foreground = c(Token::ColorTextOnWarning);
        k.button_warning = k.warning;
        k.button_warning_hover = k.warning_hover;
        k.button_warning_active = k.warning_active;
        k.button_warning_foreground = k.warning_foreground;
        k.info = c(Token::ColorInfoBg);
        k.info_hover = c(Token::ColorInfoBgHover);
        k.info_active = c(Token::ColorInfoBgActive);
        k.info_foreground = c(Token::ColorTextOnInfo);
        k.button_info = k.info;
        k.button_info_hover = k.info_hover;
        k.button_info_active = k.info_active;
        k.button_info_foreground = k.info_foreground;

        k.list = surface;
        k.list_even = surface;
        k.list_head = subtle;
        k.list_hover = hover;
        k.list_active = selected;
        k.list_active_border = accent;
        k.list_highlight_foreground = accent_text;
        k.table = surface;
        k.table_even = surface;
        k.table_head = subtle;
        k.table_head_foreground = text_muted;
        k.table_hover = hover;
        k.table_active = selected;
        k.table_active_border = accent;
        k.table_row_border = border_subtle;

        k.sidebar = surface;
        k.sidebar_foreground = text;
        k.sidebar_border = border_subtle;
        k.sidebar_accent = accent_subtle;
        k.sidebar_accent_foreground = accent_text;
        k.sidebar_primary = accent;
        k.sidebar_primary_foreground = on_accent;
        k.title_bar = surface;
        k.title_bar_border = border_subtle;
        k.status_bar = surface;
        k.status_bar_border = border_subtle;
        k.tab = surface;
        k.tab_active = canvas;
        k.tab_active_foreground = text;
        k.tab_foreground = text_muted;
        k.tab_bar = subtle;
        k.tab_bar_segmented = subtle;
        k.group_box = subtle;
        k.group_box_foreground = text;
        k.accordion = surface;
        k.description_list_label = subtle;
        k.description_list_label_foreground = text_muted;
        k.skeleton = muted;
        k.progress_bar = accent;
        k.slider_bar = accent;
        k.slider_thumb = on_accent;
        // A track that shows on every surface: `muted` is lost on dark ones.
        k.switch = with_alpha(text_muted, 0.6);
        k.switch_thumb = surface;
        k.scrollbar = with_alpha(canvas, 0.0);
        k.scrollbar_thumb = with_alpha(text_muted, 0.4);
        k.scrollbar_thumb_hover = with_alpha(text_muted, 0.6);
        k.chart_1 = accent;
        k.chart_2 = c(Token::ColorInfoBg);
        k.chart_3 = c(Token::ColorSuccessBg);
        k.chart_4 = c(Token::ColorWarningBg);
        k.chart_5 = c(Token::ColorDangerBg);
        k.chart_grid = border_subtle;
        k.red = c(Token::ColorDangerText);
        k.red_light = c(Token::ColorDangerBgSubtle);
        k.green = c(Token::ColorSuccessText);
        k.green_light = c(Token::ColorSuccessBgSubtle);
        k.blue = c(Token::ColorInfoText);
        k.blue_light = c(Token::ColorInfoBgSubtle);
        k.yellow = c(Token::ColorWarningText);
        k.yellow_light = c(Token::ColorWarningBgSubtle);
        k.magenta = accent_text;
        k.magenta_light = accent_subtle;
        k.cyan = c(Token::ColorInfoText);
        k.cyan_light = c(Token::ColorInfoBgSubtle);
        kit.highlight_theme = Arc::new(highlighting(theme));
    });
}

/// Whether this computer has the font `family`: a missing one resolves to
/// the same font as a name nothing has.
fn is_installed(family: &str, cx: &App) -> bool {
    let fonts = cx.text_system();
    let resolve = |family: &str| fonts.resolve_font(&gpui_kit::font(family.to_owned()));
    resolve(family) != resolve("a206-no-such-font")
}

/// The colors of code: the palette's own text colors, which stay readable on
/// its pages.
fn highlighting(theme: Theme) -> HighlightTheme {
    let c = |token| theme.color(token);
    let mut code = match theme.scheme() {
        Scheme::Dark => HighlightTheme::default_dark(),
        _ => HighlightTheme::default_light(),
    }
    .as_ref()
    .clone();
    code.name = "future-css".to_owned();
    let style = &mut code.style;
    style.editor_background = Some(c(Token::ColorBgCanvas));
    style.editor_foreground = Some(c(Token::ColorTextDefault));
    style.editor_active_line = Some(c(Token::ColorBgSubtle));
    style.editor_line_number = Some(c(Token::ColorTextMuted));
    style.editor_active_line_number = Some(c(Token::ColorTextDefault));
    style.editor_gutter_background = Some(c(Token::ColorBgCanvas));
    let parts = [
        (
            Token::ColorAccentText,
            &["keyword", "tag", "title", "preproc", "label"][..],
        ),
        (
            Token::ColorSuccessText,
            &[
                "string",
                "string.escape",
                "string.regex",
                "string.special",
                "string.special.symbol",
                "text.literal",
                "text.code.span",
            ],
        ),
        (
            Token::ColorWarningText,
            &[
                "number",
                "boolean",
                "constant",
                "attribute",
                "variable.special",
                "tag.doctype",
                "punctuation.special",
                "punctuation.list_marker",
            ],
        ),
        (
            Token::ColorInfoText,
            &[
                "type",
                "function",
                "constructor",
                "enum",
                "variant",
                "link_text",
                "link_uri",
            ],
        ),
        (
            Token::ColorTextMuted,
            &[
                "comment",
                "comment.doc",
                "hint",
                "predictive",
                "punctuation",
                "punctuation.bracket",
                "punctuation.delimiter",
            ],
        ),
        (
            Token::ColorTextDefault,
            &[
                "variable",
                "property",
                "operator",
                "embedded",
                "primary",
                "emphasis",
                "emphasis.strong",
            ],
        ),
    ];
    let mut colors = serde_json::Map::new();
    for (token, names) in parts {
        let color = gpui_kit::Rgba::from(c(token));
        for name in names {
            let mut look = serde_json::json!({ "color": color });
            match *name {
                "title" | "emphasis.strong" => look["font_weight"] = 700.into(),
                "comment" | "comment.doc" | "emphasis" => look["font_style"] = "italic".into(),
                _ => {}
            }
            colors.insert((*name).to_owned(), look);
        }
    }
    match serde_json::from_value::<SyntaxColors>(colors.into()) {
        Ok(syntax) => style.syntax = syntax,
        Err(error) => tracing::error!(%error, "code keeps the component set's colors"),
    }
    code
}

fn with_alpha(color: Hsla, alpha: f32) -> Hsla {
    Hsla { a: alpha, ..color }
}
