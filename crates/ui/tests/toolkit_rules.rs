//! The application styles itself only through fc-dioxus.
//!
//! General-purpose classes live in future-css and reach this app through
//! fc-dioxus components and typed helpers (`Stack`, `Cluster`, `Text`,
//! `ButtonLook`, ...). Two things would quietly undo that, so both fail here:
//! a Rust string literal that spells an `fc-` class, and an `app.css` rule
//! that is not scoped to the app's own `a206-` namespace.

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
