//! Bundled workspace extension. Every file access is a host call that the
//! gateway authorizes against the caller's `read_workspace` grant.
use a206_extension_sdk::{
    Args, ByteBuf, DirEntry, EntryKind, Extension, Field, FileChange, FilePatch, GuestError,
    HostErrorCode, Node, PatchResult, SearchOptions, Tone, ToolOutput, TriggerOutput, UiEvent,
    View, bool_arg, excerpt, fingerprint, host, int_arg, prefix, string_arg,
};

mod patch;

struct Workspace;
a206_extension_sdk::export!(Workspace);

/// State key for the overview's "show hidden entries" preference.
const SHOW_HIDDEN: &str = "show_hidden";
const TOGGLE_HIDDEN: &str = "toggle-hidden";
const README_LINES: usize = 40;
const DEFAULT_MATCHES: i64 = 100;
const DEFAULT_FOUND: i64 = 200;
/// Most bytes of a changed file's text a `file_changed` report quotes.
const REPORT_TEXT: usize = 8 * 1024;

impl Extension for Workspace {
    fn tool(name: &str, args: &Args) -> Result<ToolOutput, GuestError> {
        match name {
            "list_directory" => {
                let path = string_arg(args, "path")?.unwrap_or(".");
                let mut entries = host::list_directory(path)?;
                sort(&mut entries);
                let text = if entries.is_empty() {
                    "(empty directory)".into()
                } else {
                    entries.iter().map(line).collect::<Vec<_>>().join("\n")
                };
                Ok(ToolOutput { text })
            }
            "read_text_file" => {
                let path = required(args, "path")?;
                Ok(ToolOutput {
                    text: excerpt(text(host::read_file(path)?)?),
                })
            }
            "search_text" => {
                let query = required(args, "query")?;
                let path = string_arg(args, "path")?.unwrap_or(".");
                let max = int_arg(args, "max_matches")?.unwrap_or(DEFAULT_MATCHES);
                let max = u32::try_from(max.clamp(1, 500)).unwrap_or(1);
                let options = SearchOptions {
                    regex: bool_arg(args, "regex")?.unwrap_or(false),
                    ignore_case: bool_arg(args, "ignore_case")?.unwrap_or(false),
                    include: string_arg(args, "include")?,
                    include_ignored: bool_arg(args, "include_ignored")?.unwrap_or(false),
                };
                let found = host::search_pattern(path, query, options, max)?;
                let mut lines: Vec<String> = found
                    .matches
                    .iter()
                    .map(|m| format!("{}:{}: {}", m.path, m.line, m.text))
                    .collect();
                if lines.is_empty() {
                    lines.push("no matches".into());
                }
                if found.truncated {
                    lines.push("[more matches may exist; the search stopped at a limit]".into());
                }
                Ok(ToolOutput {
                    text: excerpt(lines.join("\n")),
                })
            }
            "find_files" => {
                let pattern = required(args, "pattern")?;
                let path = string_arg(args, "path")?.unwrap_or(".");
                let max = int_arg(args, "max_results")?.unwrap_or(DEFAULT_FOUND);
                let max = u32::try_from(max.clamp(1, 1000)).unwrap_or(1);
                let ignored = bool_arg(args, "include_ignored")?.unwrap_or(false);
                let found = host::find_including(path, pattern, ignored, max)?;
                let mut lines: Vec<String> = found
                    .entries
                    .iter()
                    .map(|entry| match entry.kind {
                        EntryKind::Directory => format!("{}/", entry.path),
                        EntryKind::Symlink => format!("{} (link)", entry.path),
                        _ => entry.path.clone(),
                    })
                    .collect();
                if lines.is_empty() {
                    lines.push("nothing matches".into());
                }
                if found.truncated {
                    lines.push("[more entries may match; the walk stopped at a limit]".into());
                }
                Ok(ToolOutput {
                    text: excerpt(lines.join("\n")),
                })
            }
            "write_text_file" => {
                let path = required(args, "path")?;
                let text = required(args, "text")?;
                let overwrite = bool_arg(args, "overwrite")?.unwrap_or(false);
                if let Some((parent, _)) = path.rsplit_once('/')
                    && !parent.is_empty()
                {
                    host::create_directory(parent)?;
                }
                host::write_file(path, text.as_bytes(), overwrite)?;
                Ok(ToolOutput {
                    text: format!("wrote {} bytes to {path}", text.len()),
                })
            }
            "edit_text_file" => {
                let path = required(args, "path")?;
                host::edit_file(
                    path,
                    required(args, "old_text")?,
                    required(args, "new_text")?,
                )?;
                Ok(ToolOutput {
                    text: format!("edited {path}"),
                })
            }
            "apply_patch" => {
                let files = patch::parse(required(args, "patch")?)
                    .map_err(|error| GuestError::new("invalid_patch", error.to_string()))?;
                let check_only = bool_arg(args, "check_only")?.unwrap_or(false);
                let result = host::patch_files(files.clone(), check_only)?;
                patched(&files, result, check_only).map(|text| ToolOutput { text })
            }
            "create_directory" => {
                let path = required(args, "path")?;
                host::create_directory(path)?;
                Ok(ToolOutput {
                    text: format!("created directory {path}"),
                })
            }
            "path_info" => {
                let path = string_arg(args, "path")?.unwrap_or(".");
                let info = host::stat_path(path)?;
                let kind = match info.kind {
                    EntryKind::File => "file",
                    EntryKind::Directory => "directory",
                    EntryKind::Symlink => "symlink",
                    EntryKind::Other => "other",
                };
                let modified = info
                    .modified_at
                    .map_or_else(|| "unknown".into(), |secs| format!("{secs} (unix)"));
                Ok(ToolOutput {
                    text: format!(
                        "{path}\nkind: {kind}\nsize: {} bytes ({})\nmodified: {modified}\nreadonly: {}",
                        info.size,
                        human_bytes(info.size),
                        info.readonly
                    ),
                })
            }
            "disk_space" => {
                let path = string_arg(args, "path")?.unwrap_or(".");
                let space = host::disk_space(path)?;
                Ok(ToolOutput {
                    text: format!(
                        "{path}\ntotal: {} bytes ({})\navailable: {} bytes ({})\nfree: {} bytes ({})",
                        space.total_bytes,
                        human_bytes(space.total_bytes),
                        space.available_bytes,
                        human_bytes(space.available_bytes),
                        space.free_bytes,
                        human_bytes(space.free_bytes)
                    ),
                })
            }
            "move_path" => {
                let from = required(args, "from")?;
                let to = required(args, "to")?;
                let overwrite = bool_arg(args, "overwrite")?.unwrap_or(false);
                host::move_path(from, to, overwrite)?;
                Ok(ToolOutput {
                    text: format!("moved {from} -> {to}"),
                })
            }
            "copy_path" => {
                let from = required(args, "from")?;
                let to = required(args, "to")?;
                let overwrite = bool_arg(args, "overwrite")?.unwrap_or(false);
                host::copy_path(from, to, overwrite)?;
                Ok(ToolOutput {
                    text: format!("copied {from} -> {to}"),
                })
            }
            "delete_path" => {
                let path = required(args, "path")?;
                let recursive = bool_arg(args, "recursive")?.unwrap_or(false);
                host::delete_path(path, recursive)?;
                Ok(ToolOutput {
                    text: format!("deleted {path}"),
                })
            }
            _ => Err(GuestError::new("unknown_tool", format!("no tool `{name}`"))),
        }
    }

    fn trigger(
        name: &str,
        _job: &str,
        args: &Args,
        cursor: Option<&[u8]>,
    ) -> Result<TriggerOutput, GuestError> {
        if name != "file_changed" {
            return Err(GuestError::new(
                "unknown_trigger",
                format!("no trigger `{name}`"),
            ));
        }
        file_changed(required(args, "path")?, cursor)
    }

    fn panel(id: &str, event: Option<&UiEvent>) -> Result<View, GuestError> {
        if id != "overview" {
            return Err(GuestError::new("unknown_panel", format!("no panel `{id}`")));
        }
        let mut show_hidden = host::state_get(SHOW_HIDDEN)?.is_some();
        // List first: a toggle is saved only when the panel can show it.
        let mut entries = host::list_directory(".")?;
        if event.is_some_and(|event| event.element == TOGGLE_HIDDEN) {
            show_hidden = !show_hidden;
            host::state_put(SHOW_HIDDEN, show_hidden.then_some(&[1][..]))?;
        }
        let hidden = entries.iter().filter(|e| e.name.starts_with('.')).count();
        if !show_hidden {
            entries.retain(|entry| !entry.name.starts_with('.'));
        }
        sort(&mut entries);
        let count = |kind| entries.iter().filter(|e| e.kind == kind).count();
        let mut nodes = vec![
            Node::Heading {
                text: "Workspace files".into(),
            },
            Node::Fields {
                rows: vec![
                    field("Folders", count(EntryKind::Directory)),
                    field("Files", count(EntryKind::File)),
                    field("Hidden entries", hidden),
                ],
            },
            Node::List {
                items: entries.iter().map(line).collect(),
            },
            Node::Button {
                id: TOGGLE_HIDDEN.into(),
                label: if show_hidden {
                    "Hide hidden entries"
                } else {
                    "Show hidden entries"
                }
                .into(),
            },
        ];
        if let Some(readme) = entries
            .iter()
            .find(|e| e.kind == EntryKind::File && e.name.eq_ignore_ascii_case("readme.md"))
        {
            // A README that cannot be shown is reported in the panel, not
            // allowed to hide the rest of the overview.
            let excerpt = host::read_file(&readme.name)
                .map_err(GuestError::from)
                .and_then(text)
                .map(|text| Node::Code {
                    text: text
                        .lines()
                        .take(README_LINES)
                        .collect::<Vec<_>>()
                        .join("\n"),
                });
            nodes.push(Node::Section {
                title: Some(readme.name.clone()),
                nodes: vec![excerpt.unwrap_or_else(|error| Node::Badge {
                    text: error.message,
                    tone: Tone::Warning,
                })],
            });
        }
        Ok(View { nodes })
    }
}

/// What a patch did, or why it stopped: a failure says which files were
/// already written, so the agent never takes a partial patch for none.
fn patched(
    files: &[FilePatch],
    result: PatchResult,
    check_only: bool,
) -> Result<String, GuestError> {
    let describe = |file: &FilePatch| {
        let (create, change, delete) = if check_only {
            ("create", "change", "delete")
        } else {
            ("created", "changed", "deleted")
        };
        match (file.change, file.hunks.len()) {
            (FileChange::Create, _) => format!("{create} {}", file.path),
            (FileChange::Modify, 1) => format!("{change} {} (1 hunk)", file.path),
            (FileChange::Modify, hunks) => format!("{change} {} ({hunks} hunks)", file.path),
            (FileChange::Delete, _) => format!("{delete} {}", file.path),
        }
    };
    if let Some(failed) = result.failed {
        let written = if result.changed.is_empty() {
            "No file was changed.".to_string()
        } else {
            format!(
                "Already changed: {}. The files after {} were not changed.",
                result.changed.join(", "),
                failed.path
            )
        };
        return Err(GuestError::new(
            failed.failure.code.as_str(),
            format!("{}: {} {written}", failed.path, failed.failure.message),
        ));
    }
    let done: Vec<String> = files.iter().map(describe).collect();
    Ok(if check_only {
        format!("the patch applies and would: {}", done.join("; "))
    } else {
        done.join("; ")
    })
}

fn sort(entries: &mut [DirEntry]) {
    entries.sort_by(|a, b| {
        (a.kind != EntryKind::Directory, &a.name).cmp(&(b.kind != EntryKind::Directory, &b.name))
    });
}
fn line(entry: &DirEntry) -> String {
    match (entry.kind, entry.size) {
        (EntryKind::Directory, _) => format!("{}/", entry.name),
        (EntryKind::Symlink, _) => format!("{} (link)", entry.name),
        (_, Some(size)) if size >= 1024 => {
            format!("{} ({size} bytes, {})", entry.name, human_bytes(size))
        }
        (_, Some(size)) => format!("{} ({size} bytes)", entry.name),
        _ => entry.name.clone(),
    }
}
fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}
fn field(label: &str, value: usize) -> Field {
    Field {
        label: label.into(),
        value: value.to_string(),
    }
}
/// Fire when the file was created, changed or removed since the previous
/// check, which kept whether it existed and its fingerprint. The first check
/// keeps them and does not fire.
fn file_changed(path: &str, cursor: Option<&[u8]>) -> Result<TriggerOutput, GuestError> {
    let contents = match host::read_file(path) {
        Ok(bytes) => Some(bytes),
        Err(failure) if failure.code == HostErrorCode::NotFound => None,
        Err(failure) => return Err(failure.into()),
    };
    let mut print = vec![u8::from(contents.is_some())];
    print.extend(fingerprint(contents.as_deref().unwrap_or_default()).to_le_bytes());
    let fired = match cursor {
        Some(kept) if kept != print.as_slice() => Some(match &contents {
            None => format!("The file {path} was removed."),
            Some(bytes) => {
                let what = if kept.first() == Some(&0) {
                    "was created"
                } else {
                    "changed"
                };
                let mut report = format!("The file {path} {what}. ");
                match std::str::from_utf8(bytes) {
                    Ok(text) => {
                        report.push_str("Its text now begins:\n\n");
                        report.push_str(prefix(text, REPORT_TEXT));
                        if text.len() > REPORT_TEXT {
                            report.push_str("\n[the text continues]");
                        }
                    }
                    Err(_) => report.push_str(&format!(
                        "It holds {} bytes that are not UTF-8 text.",
                        bytes.len()
                    )),
                }
                report
            }
        }),
        _ => None,
    };
    Ok(TriggerOutput {
        fired,
        cursor: Some(ByteBuf::from(print)),
    })
}
fn text(bytes: Vec<u8>) -> Result<String, GuestError> {
    String::from_utf8(bytes).map_err(|_| GuestError::new("not_text", "the file is not UTF-8 text"))
}
fn required<'a>(args: &'a Args, name: &str) -> Result<&'a str, GuestError> {
    string_arg(args, name)?
        .ok_or_else(|| GuestError::new("invalid_argument", format!("`{name}` is required")))
}
