//! Richer views of what some tools did, beside their arguments and result:
//! the pages a web search found, and the changes a file edit or patch makes.
//!
//! Each view reads the call's own arguments or result text; when that text
//! is not in the shape the tool writes (an output rule shortened it, the
//! model sent something else), no view is shown and the plain trace stands.
use crate::conversation::markdown::{code_block, followable};
use a206_core::{ToolCall, ToolCallState};
use fc_dioxus::prelude::*;

mod app;
use serde::Deserialize;
use serde_json::{Map, Value};

/// The bundled web extension's search tool, by its model-facing name; calls
/// saved under the old native name show the same way.
pub(crate) const WEB_SEARCH: &str = "ext__agent206_web__web_search";
/// The bundled workspace extension's file tools, by their model-facing names.
pub(crate) const EDIT_FILE: &str = "ext__agent206_workspace__edit_text_file";
pub(crate) const WRITE_FILE: &str = "ext__agent206_workspace__write_text_file";
pub(crate) const APPLY_PATCH: &str = "ext__agent206_workspace__apply_patch";

/// The tool that starts a helper.
pub(crate) const HELPER_SPAWN: &str = "helper_spawn";

/// The helper a `helper_spawn` result names.
fn helper_started(output: &str) -> Option<uuid::Uuid> {
    serde_json::from_str::<Value>(output).ok()?["thread"]
        .as_str()?
        .parse()
        .ok()
}

/// The view for `call`, if its tool has one.
#[component]
pub(crate) fn ToolView(call: ToolCall) -> Element {
    // A call saved under a tool's old name shows as the tool now named.
    match a206_core::tools::current_tool_name(&call.tool) {
        WEB_SEARCH if call.state == ToolCallState::Succeeded => {
            match call.output.as_deref().and_then(search_results) {
                Some(found) => rsx! { SearchSources { call: call.id.clone(), found } },
                None => rsx! {},
            }
        }
        // A helper shows where its parent started it (GW-027).
        HELPER_SPAWN if call.state == ToolCallState::Succeeded => {
            match call.output.as_deref().and_then(helper_started) {
                Some(thread) => rsx! { crate::subagents::HelperCard { thread } },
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
                for (index, hunk) in files.into_iter().enumerate() {
                    DiffView { key: "{index}", before: hunk.before, after: hunk.after, context: Some(3),
                        scroll: AccessibleName::try_from(match hunk.line {
                            Some(line) => format!("Changes to {} at line {line}", hunk.path),
                            None => format!("Changes to {}", hunk.path),
                        }).ok() }
                }
            }
        }
        a206_core::app::OPEN | a206_core::app::REQUEST
            if call.state == ToolCallState::Succeeded =>
        {
            rsx! { app::PlaceCard { tool: call.tool.clone(), arguments: call.arguments.clone() } }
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

/// Part of a file's text before and after a change; `line` is where it
/// starts in the old file, when known.
#[derive(Debug, Clone, PartialEq)]
struct FileChange {
    path: String,
    line: Option<usize>,
    before: String,
    after: String,
}

fn edit(arguments_text: &str) -> Option<FileChange> {
    let args = arguments(arguments_text)?;
    Some(FileChange {
        path: text_arg(&args, "path")?,
        line: None,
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

/// Each hunk of a unified diff, file by file. A hunk stands alone: lines
/// between hunks are not in the patch, and joining hunks could make a moved
/// line look unchanged.
fn patch_files(patch: &str) -> Vec<FileChange> {
    let mut hunks: Vec<FileChange> = Vec::new();
    let mut old_path: Option<String> = None;
    let mut path: Option<String> = None;
    // Lines still due in the current hunk, old side and new side, as its
    // header counts them: a removed line that reads "--- x" is not a header.
    let mut due = (0_usize, 0_usize);
    // Which sides the hunk's last line went to, for a "\ No newline" marker.
    let mut last = (false, false);
    for line in patch.lines() {
        if line.starts_with('\\') {
            // The line before has no newline at the end of the file.
            if let Some(hunk) = hunks.last_mut() {
                if last.0 && hunk.before.ends_with('\n') {
                    hunk.before.pop();
                }
                if last.1 && hunk.after.ends_with('\n') {
                    hunk.after.pop();
                }
            }
        } else if due != (0, 0) {
            let Some(hunk) = hunks.last_mut() else { break };
            last = match line.chars().next() {
                Some('+') => (false, true),
                Some('-') => (true, false),
                _ => (true, true),
            };
            let text = line.get(1..).unwrap_or_default();
            if last.0 {
                hunk.before.push_str(text);
                hunk.before.push('\n');
                due.0 = due.0.saturating_sub(1);
            }
            if last.1 {
                hunk.after.push_str(text);
                hunk.after.push('\n');
                due.1 = due.1.saturating_sub(1);
            }
        } else if let Some(header) = line.strip_prefix("--- ") {
            old_path = Some(header_path(header));
        } else if let Some(header) = line.strip_prefix("+++ ") {
            let new_path = header_path(header);
            path = Some(match (old_path.take(), new_path.as_str()) {
                (Some(old), "/dev/null") => old,
                _ => new_path,
            });
        } else if line.starts_with("@@")
            && let Some(path) = &path
            && let Some((start, counts)) = hunk_header(line)
        {
            due = counts;
            last = (false, false);
            hunks.push(FileChange {
                path: path.clone(),
                line: Some(start),
                before: String::new(),
                after: String::new(),
            });
        }
    }
    hunks.retain(|hunk| hunk.before != hunk.after);
    hunks
}

/// Where a `@@ -a,b +c,d @@` header starts in the old file, and its old and
/// new line counts; a count left out is one.
fn hunk_header(header: &str) -> Option<(usize, (usize, usize))> {
    let mut ranges = header.trim_start_matches('@').split_whitespace();
    let range = |range: &str| -> Option<(usize, usize)> {
        match range.split_once(',') {
            Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
            None => Some((range.parse().ok()?, 1)),
        }
    };
    let (start, old) = range(ranges.next()?.strip_prefix('-')?)?;
    let (_, new) = range(ranges.next()?.strip_prefix('+')?)?;
    Some((start, (old, new)))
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
