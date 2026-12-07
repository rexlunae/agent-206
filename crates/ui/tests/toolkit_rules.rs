//! The application styles itself only through fc-dioxus.
//!
//! General-purpose classes live in future-css and reach this app through
//! fc-dioxus components and typed helpers (`Stack`, `Cluster`, `Text`,
//! `ButtonLook`, ...). Two things would quietly undo that, so both fail here:
//! a Rust string literal that spells an `fc-` class, and an `app.css` rule
//! that is not scoped to the app's own `a206-` namespace.
//!
//! Text fields come from fc-dioxus too, which writes their text only when its
//! owner changes it, so a raw text field given `value:` fails here as well.

use std::path::{Path, PathBuf};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn rust_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if path.is_dir() {
            // Tests may assert on rendered class names; generated output is not ours.
            if name != "tests" && name != "target" {
                rust_sources(&path, out);
            }
        } else if path.extension().is_some_and(|ext| ext == "rs") && name != "tests.rs" {
            out.push(path);
        }
    }
}

/// `fc-` followed by a class-name character, inside a string literal, outside
/// comments and `#[cfg(test)]` code. "fc-dioxus" (the crate's name) is allowed.
fn class_literals(source: &str) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    for (number, line) in source.lines().enumerate() {
        if line.trim_start().starts_with("#[cfg(test)]") {
            break;
        }
        let code = line.split("//").next().unwrap_or("");
        let mut in_string = false;
        let mut previous = ' ';
        let chars: Vec<char> = code.chars().collect();
        for (at, &c) in chars.iter().enumerate() {
            if c == '"' && previous != '\\' {
                in_string = !in_string;
            } else if in_string && c == 'f' {
                let rest: String = chars[at..].iter().take(10).collect();
                let starts_word =
                    !previous.is_ascii_alphanumeric() && previous != '-' && previous != '_';
                if starts_word
                    && rest.starts_with("fc-")
                    && rest.chars().nth(3).is_some_and(|n| n.is_ascii_lowercase())
                    && !rest.starts_with("fc-dioxus")
                {
                    found.push((number + 1, line.trim().to_string()));
                }
            }
            previous = c;
        }
    }
    found
}

#[test]
fn no_rust_code_spells_an_fc_class() {
    let mut files = Vec::new();
    rust_sources(&workspace().join("crates"), &mut files);
    assert!(!files.is_empty());
    let mut offenders = Vec::new();
    for file in files {
        let source = std::fs::read_to_string(&file).unwrap();
        for (line, text) in class_literals(&source) {
            offenders.push(format!("{}:{line}: {text}", file.display()));
        }
    }
    assert!(
        offenders.is_empty(),
        "use an fc-dioxus component or typed helper instead of an fc- class string \
         (if fc-dioxus lacks one, add it there):\n{}",
        offenders.join("\n")
    );
}

#[test]
fn the_check_finds_class_strings() {
    assert_eq!(class_literals(r#"div { class: "fc-stack", "x" }"#).len(), 1);
    assert_eq!(
        class_literals(r#"div { class: "a206-x fc-u-text-muted" }"#).len(),
        1
    );
    assert!(class_literals(r#"// "fc-stack" in a comment"#).is_empty());
    assert!(class_literals(r#"let crate_name = "fc-dioxus";"#).is_empty());
    assert!(class_literals(r#"let id = "abc-fc-stack";"#).is_empty());
}

/// The leading simple selector of every rule in `css`, outside at-rule preludes.
fn selectors(css: &str) -> Vec<String> {
    let mut stripped = String::new();
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        stripped.push_str(&rest[..start]);
        rest = rest[start..]
            .find("*/")
            .map_or("", |end| &rest[start + end + 2..]);
    }
    stripped.push_str(rest);
    let mut out = Vec::new();
    let mut prelude = String::new();
    for c in stripped.chars() {
        match c {
            '{' => {
                let text = prelude.trim();
                if !text.starts_with('@') && !text.starts_with("from") && !text.starts_with("to") {
                    out.extend(
                        text.split(',')
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty()),
                    );
                }
                prelude.clear();
            }
            '}' | ';' => prelude.clear(),
            _ => prelude.push(c),
        }
    }
    out
}

#[test]
fn app_css_defines_only_app_scoped_rules() {
    let css = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/app.css"))
        .unwrap();
    let found = selectors(&css);
    assert!(found.len() > 20, "parsed too few selectors: {found:?}");
    // Page-level hosts the app owns; everything else hangs off an a206- class.
    let allowed_roots = ["html", "body", "#main"];
    let general: Vec<&String> = found
        .iter()
        .filter(|selector| {
            let first = selector
                .split([' ', '>', '+', '~', ':', '['])
                .next()
                .unwrap_or("");
            !first.starts_with(".a206-") && !allowed_roots.contains(&first)
        })
        .collect();
    assert!(
        general.is_empty(),
        "app.css is for Agent 206's own a206- classes; a general-purpose class belongs \
         upstream in future-css with an fc-dioxus wrapper: {general:?}"
    );
}

/// Whether `element` sets the attribute `name`: the name, or the name in
/// quotes, after a `{` or `,` and before a `:`. A closure parameter such as
/// `|value: String|` follows a `|`, so it is not one.
fn sets(element: &str, name: &str) -> bool {
    element.match_indices(name).any(|(at, _)| {
        let before = element[..at].trim_end_matches('"').trim_end();
        let after = element[at + name.len()..]
            .trim_start_matches('"')
            .trim_start();
        (before.ends_with('{') || before.ends_with(',')) && after.starts_with(':')
    })
}

/// Each raw `input` or `textarea` rsx element in `source`, outside
/// `#[cfg(test)]` code, that sets `value` and is not a checkbox or radio
/// button (those set `checked`, and their value is what they submit).
fn valued_text_fields(source: &str) -> Vec<(usize, String)> {
    let code = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
    let mut found = Vec::new();
    for tag in ["input", "textarea"] {
        for (at, _) in code.match_indices(tag) {
            let joined = code[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_');
            let rest = &code[at + tag.len()..];
            let body = rest.trim_start();
            if joined || !body.starts_with('{') {
                continue;
            }
            let open = code.len() - body.len();
            let mut depth = 0_usize;
            let mut close = code.len();
            for (offset, c) in code[open..].char_indices() {
                match c {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            close = open + offset + 1;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let element = &code[at..close];
            if sets(element, "value") && !sets(element, "checked") {
                let line = code[..at].matches('\n').count() + 1;
                let first = element.lines().next().unwrap_or("").trim().to_string();
                found.push((line, first));
            }
        }
    }
    found.sort();
    found
}

#[test]
fn no_text_field_is_given_a_value_attribute() {
    let mut files = Vec::new();
    rust_sources(&workspace().join("crates"), &mut files);
    assert!(!files.is_empty());
    let mut offenders = Vec::new();
    for file in files {
        let source = std::fs::read_to_string(&file).unwrap();
        for (line, text) in valued_text_fields(&source) {
            offenders.push(format!("{}:{line}: {text}", file.display()));
        }
    }
    assert!(
        offenders.is_empty(),
        "Dioxus writes a text field's value: on every render, and on desktop that \
         write lands a frame late, over whatever was typed since. Use an fc-dioxus \
         text component (Input, Textarea, Search, Composer, ...) or, for a raw \
         field, fc_dioxus::prelude::use_host_text with ..host.value(&text):\n{}",
        offenders.join("\n")
    );
}

#[test]
fn the_check_finds_text_fields_given_a_value() {
    let one = |source: &str| valued_text_fields(source).len();
    assert_eq!(one(r#"input { class: "x", value: "{text}" }"#), 1);
    assert_eq!(one("textarea {\n    \"value\": text,\n}"), 1);
    assert_eq!(
        one(r#"div { input { r#type: "search", value: query() } }"#),
        1
    );
    // A checkbox's value is what it submits.
    assert_eq!(
        one(r#"input { r#type: "checkbox", checked: on, value: "a" }"#),
        0
    );
    // fc-dioxus components, handler parameters and HostText are fine.
    assert_eq!(one(r#"Input { value: ReadSignal::from(text) }"#), 0);
    assert_eq!(
        one(r#"input { onchange: move |value: String| save(value) }"#),
        0
    );
    assert_eq!(
        one(r#"input { oninput: host.report(save), ..host.value(&text) }"#),
        0
    );
    assert_eq!(one(r#"oninput { value: 1 }"#), 0);
    assert_eq!(
        one("#[cfg(test)]\nmod tests { fn f() { input { value: x } } }"),
        0
    );
}
