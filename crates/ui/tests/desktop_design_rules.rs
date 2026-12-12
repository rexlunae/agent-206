//! Executable design-intent and desktop-native invariants.
//!
//! These checks codify visual and UX rules from `AGENTS.md` into deterministic
//! tests that run on every machine without external browsers:
//! - `app.css` may only reference `--fc-*` tokens that exist in the shipped
//!   `future-css` stylesheets (never silent nonexistent fallbacks).
//! - `app.css` must not hardcode raw hex/rgb/hsl colors.
//! - Native desktop window chrome keeps a fixed `100dvh` frame with internal
//!   scrollable bodies rather than webpage-style document scrolling.

use dioxus::prelude::*;
use fc_dioxus::prelude::*;
use std::{collections::BTreeSet, path::Path};

fn strip_css_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        rest = rest[start..]
            .find("*/")
            .map_or("", |end| &rest[start + end + 2..]);
    }
    out.push_str(rest);
    out
}

/// Extract every `--fc-<name>` token identifier appearing in `css`.
fn extract_fc_tokens(css: &str) -> BTreeSet<String> {
    let bytes = css.as_bytes();
    let mut tokens = BTreeSet::new();
    let mut i = 0;
    while i + 5 <= bytes.len() {
        if &bytes[i..i + 5] == b"--fc-" {
            let start = i;
            i += 5;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-' || bytes[i] == b'_')
            {
                i += 1;
            }
            if i > start + 5 {
                tokens.insert(css[start..i].to_owned());
            }
        } else {
            i += 1;
        }
    }
    tokens
}

/// Extract every `var(--fc-<name>` reference in `css` (ignoring declarations like
/// `--fc-chat-bg: transparent;` that override a component's local custom property).
fn extract_referenced_fc_tokens(css: &str) -> BTreeSet<String> {
    let stripped = strip_css_comments(css);
    let mut refs = BTreeSet::new();
    let mut rest = stripped.as_str();
    while let Some(idx) = rest.find("var(") {
        rest = &rest[idx + 4..];
        let trimmed = rest.trim_start();
        if trimmed.starts_with("--fc-") {
            let end = trimmed
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
                .unwrap_or(trimmed.len());
            refs.insert(trimmed[..end].to_owned());
        }
    }
    refs
}

/// Render `FutureCss { stylesheets: Stylesheets::Inline }` once to inspect the
/// exact upstream `future-css` CSS shipped with the pinned `fc-dioxus` revision.
fn upstream_future_css() -> String {
    #[component]
    fn Probe() -> Element {
        rsx! {
            FutureCss {
                stylesheets: Stylesheets::Inline,
                div { "probe" }
            }
        }
    }
    let mut dom = VirtualDom::new(Probe);
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

#[test]
fn app_css_only_references_real_future_css_tokens() {
    let app_css =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/app.css"))
            .expect("read app.css");
    let upstream = upstream_future_css();
    let defined = extract_fc_tokens(&upstream);
    assert!(
        defined.len() > 50,
        "expected shipped future-css stylesheets to define many --fc-* tokens, found {}",
        defined.len()
    );

    let referenced = extract_referenced_fc_tokens(&app_css);
    let missing: Vec<&String> = referenced
        .iter()
        .filter(|token| !defined.contains(*token))
        .collect();
    assert!(
        missing.is_empty(),
        "crates/ui/assets/app.css references nonexistent future-css token(s): {missing:?}"
    );
}

#[test]
fn app_css_uses_theme_tokens_never_hardcoded_colors() {
    let app_css =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/app.css"))
            .expect("read app.css");
    let stripped = strip_css_comments(&app_css);
    let mut offenders = Vec::new();
    for (idx, line) in stripped.lines().enumerate() {
        let lower = line.to_ascii_lowercase();
        let has_func_color = lower.contains("rgb(")
            || lower.contains("rgba(")
            || lower.contains("hsl(")
            || lower.contains("hsla(");
        // Hex color values appear after `:` or whitespace inside declarations (not `#main`).
        let has_hex_color = line.split_once(':').is_some_and(|(_, rhs)| {
            let bytes = rhs.as_bytes();
            bytes.windows(4).any(|w| {
                w[0] == b'#'
                    && w[1].is_ascii_hexdigit()
                    && w[2].is_ascii_hexdigit()
                    && w[3].is_ascii_hexdigit()
            })
        });
        if has_func_color || has_hex_color {
            offenders.push(format!("app.css:{}: {}", idx + 1, line.trim()));
        }
    }
    assert!(
        offenders.is_empty(),
        "app.css must use future-css tokens or color-mix() of tokens instead of hardcoded colors:\n{}",
        offenders.join("\n")
    );
}

#[test]
fn native_window_keeps_fixed_desktop_viewport_frame() {
    let app_css =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/app.css"))
            .expect("read app.css");
    let stripped = strip_css_comments(&app_css);
    assert!(
        stripped.contains(".a206-native-window") && stripped.contains("block-size: 100dvh"),
        "native desktop secondary windows must occupy a fixed 100dvh frame"
    );
    assert!(
        stripped.contains(".a206-native-window__body") && stripped.contains("overflow-y: auto"),
        "native desktop window body must scroll internally while keeping footer anchored"
    );
}
