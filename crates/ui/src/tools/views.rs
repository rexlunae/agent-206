//! Richer views of what some tools did, beside their arguments and result:
//! the pages a web search found, and the changes a file edit or patch makes.
//!
//! Each view reads the call's own arguments or result text; when that text
//! is not in the shape the tool writes (an output rule shortened it, the
//! model sent something else), no view is shown and the plain trace stands.
use crate::conversation::markdown::{code_block, followable};
use a206_core::{ToolCall, ToolCallState};
use fc_dioxus::prelude::*;
use serde::Deserialize;
use serde_json::{Map, Value};

/// The gateway's web search tool.
pub(crate) const WEB_SEARCH: &str = "web_search";
/// The bundled workspace extension's file tools, by their model-facing names.
pub(crate) const EDIT_FILE: &str = "ext__agent206_workspace__edit_text_file";
pub(crate) const WRITE_FILE: &str = "ext__agent206_workspace__write_text_file";
pub(crate) const APPLY_PATCH: &str = "ext__agent206_workspace__apply_patch";

/// The view for `call`, if its tool has one.
#[component]
pub(crate) fn ToolView(call: ToolCall) -> Element {
    match call.tool.as_str() {
        WEB_SEARCH if call.state == ToolCallState::Succeeded => {
            match call.output.as_deref().and_then(search_results) {
                Some(found) => rsx! { SearchSources { call: call.id.clone(), found } },
                None => rsx! {},
            }
        }
        EDIT_FILE => match edit(&call.arguments) {
            Some(edit) => rsx! {
                DiffView { before: edit.before, after: edit.after, context: Some(3),
                    scroll: AccessibleName::try_from(format!("Changes to {}", edit.path)).ok() }
            },
            None => rsx! {},
        },
        WRITE_FILE => match written(&call.arguments) {
            Some((path, text)) => rsx! {
                Disclosure { summary: rsx! { "Contents written to {path}" },
                    {code_block(language(&path), &text)}
                }
            },
            None => rsx! {},
        },
        APPLY_PATCH => {
            let files = arguments(&call.arguments)
                .and_then(|args| text_arg(&args, "patch"))
                .map(|patch| patch_files(&patch))
                .unwrap_or_default();
            rsx! {
                for (index, file) in files.into_iter().enumerate() {
                    DiffView { key: "{index}", before: file.before, after: file.after, context: Some(3),
                        scroll: AccessibleName::try_from(format!("Changes to {}", file.path)).ok() }
                }
            }
        }
        _ => rsx! {},
    }
}

/// One page a search found, as the search tool writes it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct Found {
    #[serde(default)]
    title: Option<String>,
    url: String,
}

#[derive(Deserialize)]
struct SearchOutput {
    results: Vec<Found>,
}

/// The pages in a search result, keeping only those a reader can follow.
fn search_results(output: &str) -> Option<Vec<Found>> {
    let parsed: SearchOutput = serde_json::from_str(output).ok()?;
    let found: Vec<Found> = parsed
        .results
        .into_iter()
        .filter_map(|found| {
            followable(&found.url)
                .filter(|url| !url.starts_with("mailto:"))
                .map(|url| Found { url, ..found })
        })
        .collect();
    (!found.is_empty()).then_some(found)
}

/// The pages a search found, numbered.
#[component]
fn SearchSources(call: String, found: Vec<Found>) -> Element {
    // Ids name each source on the page; a provider's call id may hold anything.
    let stem: String = call.chars().filter(char::is_ascii_alphanumeric).collect();
    rsx! {
        Sources { label: name!("Pages the search found"),
            for (index, page) in found.iter().enumerate() {
                if let Ok(id) = Id::try_from(format!("source-{stem}-{index}")) {
                    Source { key: "{index}", id, index: u32::try_from(index + 1).unwrap_or(u32::MAX), href: page.url.clone(),
                        title: rsx! { "{page.title.clone().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| page.url.clone())}" },
                        domain: domain(&page.url).map(|domain| rsx! { "{domain}" }),
                    }
                }
            }
        }
    }
}

/// The host part of a web address.
fn domain(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let host = rest.split(['/', '?', '#']).next()?;
    let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
    (!host.is_empty()).then(|| host.trim_start_matches("www.").to_owned())
}

fn arguments(text: &str) -> Option<Map<String, Value>> {
    serde_json::from_str(text).ok()
}

fn text_arg(args: &Map<String, Value>, name: &str) -> Option<String> {
    args.get(name)?.as_str().map(str::to_owned)
}

/// One file's text before and after a change.
#[derive(Debug, Clone, PartialEq)]
struct FileChange {
    path: String,
    before: String,
    after: String,
}

fn edit(arguments_text: &str) -> Option<FileChange> {
    let args = arguments(arguments_text)?;
    Some(FileChange {
        path: text_arg(&args, "path")?,
        before: text_arg(&args, "old_text")?,
        after: text_arg(&args, "new_text")?,
    })
}

fn written(arguments_text: &str) -> Option<(String, String)> {
    let args = arguments(arguments_text)?;
    Some((text_arg(&args, "path")?, text_arg(&args, "text")?))
}

/// The highlighter's language for a file, by its extension.
fn language(path: &str) -> Option<&str> {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.')
        .map(|(_, extension)| extension)
        .filter(|extension| CodeSource::supports(extension))
}

/// The changed lines of each file in a unified diff, hunk after hunk. Lines
/// between hunks are not in the patch, so they are not shown.
fn patch_files(patch: &str) -> Vec<FileChange> {
    let mut files: Vec<FileChange> = Vec::new();
    let mut old_path: Option<String> = None;
    // Lines still due in the current hunk, old side and new side, as its
    // header counts them: a removed line that reads "--- x" is not a header.
    let mut due = (0_usize, 0_usize);
    for line in patch.lines() {
        if due != (0, 0) {
            let Some(file) = files.last_mut() else { break };
            let (before, after) = match line.chars().next() {
                Some('+') => (false, true),
                Some('-') => (true, false),
                Some('\\') => continue,
                _ => (true, true),
            };
            let text = line.get(1..).unwrap_or_default();
            if before {
                file.before.push_str(text);
                file.before.push('\n');
                due.0 = due.0.saturating_sub(1);
            }
            if after {
                file.after.push_str(text);
                file.after.push('\n');
                due.1 = due.1.saturating_sub(1);
            }
        } else if let Some(path) = line.strip_prefix("--- ") {
            old_path = Some(header_path(path));
        } else if let Some(path) = line.strip_prefix("+++ ") {
            let new_path = header_path(path);
            let path = match (old_path.take(), new_path.as_str()) {
                (Some(old), "/dev/null") => old,
                _ => new_path,
            };
            files.push(FileChange {
                path,
                before: String::new(),
                after: String::new(),
            });
        } else if line.starts_with("@@") && !files.is_empty() {
            due = hunk_counts(line).unwrap_or_default();
        }
    }
    files.retain(|file| file.before != file.after);
    files
}

/// The old and new line counts of a `@@ -a,b +c,d @@` header; a count left
/// out is one.
fn hunk_counts(header: &str) -> Option<(usize, usize)> {
    let mut ranges = header.trim_start_matches('@').split_whitespace();
    let count = |range: &str| match range.split_once(',') {
        Some((_, count)) => count.parse().ok(),
        None => Some(1),
    };
    let old = count(ranges.next()?.strip_prefix('-')?)?;
    let new = count(ranges.next()?.strip_prefix('+')?)?;
    Some((old, new))
}

/// A path from a `---`/`+++` header, without git's `a/`/`b/` and any timestamp.
fn header_path(header: &str) -> String {
    let path = header.split('\t').next().unwrap_or(header).trim();
    path.strip_prefix("a/")
        .or_else(|| path.strip_prefix("b/"))
        .unwrap_or(path)
        .to_owned()
}

#[cfg(test)]
mod tests;
