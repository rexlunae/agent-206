//! Jupyter notebook (`.ipynb`) parser, reader and outliner.
#![forbid(unsafe_code)]

use crate::{error::ViewerError, host::MAX_DOCUMENT_BYTES};
use a206_extension_sdk::prefix;
use serde::Deserialize;
use std::collections::BTreeMap;

/// Maximum raw `.ipynb` file size accepted by the viewer (matches gateway `ReadFile` cap).
pub const MAX_NOTEBOOK_BYTES: usize = MAX_DOCUMENT_BYTES;
pub const DEFAULT_MAX_CELLS: i64 = 30;
pub const MAX_CELLS_LIMIT: i64 = 200;
const MAX_CELL_SOURCE_BYTES: usize = 16 * 1024;
const MAX_OUTPUT_TEXT_BYTES: usize = 4 * 1024;
const MAX_OUTLINE_CELLS: usize = 500;
const MAX_TRACEBACK_LINES: usize = 40;

#[derive(Debug, Deserialize)]
struct RawNotebook {
    #[serde(default)]
    nbformat: Option<u32>,
    #[serde(default)]
    nbformat_minor: Option<u32>,
    #[serde(default)]
    metadata: RawMetadata,
    cells: Vec<RawCell>,
}

#[derive(Debug, Default, Deserialize)]
struct RawMetadata {
    #[serde(default)]
    kernelspec: Option<KernelSpec>,
    #[serde(default)]
    language_info: Option<LanguageInfo>,
}

#[derive(Debug, Default, Deserialize)]
struct KernelSpec {
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    language: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct LanguageInfo {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    version: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawCell {
    cell_type: String,
    #[serde(default)]
    execution_count: Option<u64>,
    #[serde(default)]
    source: StringOrLines,
    #[serde(default)]
    outputs: Vec<RawOutput>,
    #[serde(default)]
    attachments: BTreeMap<String, BTreeMap<String, serde_json::Value>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(untagged)]
enum StringOrLines {
    #[default]
    Empty,
    Single(String),
    Lines(Vec<String>),
}

impl StringOrLines {
    fn into_text(self) -> String {
        match self {
            Self::Empty => String::new(),
            Self::Single(text) => text,
            Self::Lines(lines) => lines.concat(),
        }
    }

    fn text_joined(&self) -> String {
        match self {
            Self::Empty => String::new(),
            Self::Single(text) => text.clone(),
            Self::Lines(lines) => lines.concat(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawOutput {
    output_type: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    text: StringOrLines,
    #[serde(default)]
    data: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    ename: Option<String>,
    #[serde(default)]
    evalue: Option<String>,
    #[serde(default)]
    traceback: Vec<String>,
}

/// Options for reading cells from a `.ipynb` notebook.
#[derive(Debug, Clone, Copy)]
pub struct ReadOptions {
    pub start_cell: usize,
    pub max_cells: usize,
    pub include_outputs: bool,
}

fn parse(path: &str, bytes: &[u8]) -> Result<RawNotebook, ViewerError> {
    if bytes.len() > MAX_NOTEBOOK_BYTES {
        return Err(ViewerError::TooLarge {
            path: path.into(),
            size: bytes.len(),
            limit: MAX_NOTEBOOK_BYTES,
        });
    }
    let notebook: RawNotebook =
        serde_json::from_slice(bytes).map_err(|source| ViewerError::InvalidNotebookJson {
            path: path.into(),
            source,
        })?;
    for (index, cell) in notebook.cells.iter().enumerate() {
        if cell.cell_type.trim().is_empty() {
            return Err(ViewerError::InvalidNotebook {
                path: path.into(),
                reason: format!("cell {index} has an empty cell_type"),
            });
        }
    }
    Ok(notebook)
}

/// Read a range of cells from a Jupyter notebook.
pub fn read(path: &str, bytes: &[u8], options: ReadOptions) -> Result<String, ViewerError> {
    let notebook = parse(path, bytes)?;
    let total = notebook.cells.len();
    let mut out = Vec::new();
    push_header(&mut out, path, &notebook);

    if total == 0 {
        out.push("Cells: 0".into());
        return Ok(out.join("\n"));
    }

    let start = options.start_cell.min(total);
    let end = start.saturating_add(options.max_cells).min(total);
    if start >= total {
        out.push(format!(
            "Cells: {total} (start_cell {} is past the last cell index {})",
            options.start_cell,
            total - 1
        ));
        return Ok(out.join("\n"));
    }

    out.push(format!("Cells: {total} (showing {start}..{end})"));

    for (index, cell) in notebook
        .cells
        .into_iter()
        .enumerate()
        .skip(start)
        .take(end - start)
    {
        out.push(String::new());
        let exec = match (cell.cell_type.as_str(), cell.execution_count) {
            ("code", Some(n)) => format!(" (exec: {n})"),
            ("code", None) => " (exec: -)".into(),
            _ => String::new(),
        };
        out.push(format!("--- Cell [{index}] {}{exec} ---", cell.cell_type));

        let source = cell.source.into_text();
        if source.is_empty() {
            out.push("(empty)".into());
        } else {
            out.push(truncate_block(
                &source,
                MAX_CELL_SOURCE_BYTES,
                "cell source",
            ));
        }

        if !cell.attachments.is_empty() {
            for (name, mimes) in &cell.attachments {
                for (mime, payload) in mimes {
                    let size = payload_byte_count(mime, payload);
                    out.push(format!(
                        "[attachment {name} ({mime}): {size} bytes omitted]"
                    ));
                }
            }
        }

        if options.include_outputs && !cell.outputs.is_empty() {
            out.push("Outputs:".into());
            for output in &cell.outputs {
                format_output(&mut out, output);
            }
        }
    }

    if end < total {
        out.push(String::new());
        out.push(format!(
            "[more cells follow: pass start_cell={end} to continue]"
        ));
    }

    Ok(out.join("\n"))
}

/// Produce a compact outline of a Jupyter notebook.
pub fn outline(path: &str, bytes: &[u8]) -> Result<String, ViewerError> {
    let notebook = parse(path, bytes)?;
    let total = notebook.cells.len();
    let mut code_count = 0usize;
    let mut markdown_count = 0usize;
    let mut raw_count = 0usize;
    let mut other_count = 0usize;
    let mut error_cells = 0usize;

    for cell in &notebook.cells {
        match cell.cell_type.as_str() {
            "code" => {
                code_count += 1;
                if cell.outputs.iter().any(|o| o.output_type == "error") {
                    error_cells += 1;
                }
            }
            "markdown" => markdown_count += 1,
            "raw" => raw_count += 1,
            _ => other_count += 1,
        }
    }

    let mut out = Vec::new();
    push_header(&mut out, path, &notebook);
    let mut counts =
        format!("Cells: {total} (code: {code_count}, markdown: {markdown_count}, raw: {raw_count}");
    if other_count > 0 {
        counts.push_str(&format!(", other: {other_count}"));
    }
    counts.push(')');
    if error_cells > 0 {
        counts.push_str(&format!(" | errors: {error_cells} cell(s)"));
    }
    out.push(counts);

    if total == 0 {
        return Ok(out.join("\n"));
    }

    out.push(String::new());
    for (index, cell) in notebook.cells.iter().take(MAX_OUTLINE_CELLS).enumerate() {
        let source = cell.source.text_joined();
        let line_count = source.lines().count();
        match cell.cell_type.as_str() {
            "markdown" => {
                let headings: Vec<&str> = source
                    .lines()
                    .map(str::trim)
                    .filter(|line| line.starts_with('#'))
                    .take(3)
                    .collect();
                let summary = if !headings.is_empty() {
                    headings.join(" / ")
                } else {
                    first_non_empty_line(&source).unwrap_or("(empty)").into()
                };
                out.push(format!(
                    "[{index}] markdown: {}",
                    single_line(&summary, 120)
                ));
            }
            "code" => {
                let exec = cell
                    .execution_count
                    .map_or_else(|| "-".into(), |n| n.to_string());
                let sig = first_code_line(&source).unwrap_or("(empty)");
                let mut entry = format!(
                    "[{index}] code [in {exec}] ({line_count} lines): {}",
                    single_line(sig, 100)
                );
                if let Some(err) = cell.outputs.iter().find(|o| o.output_type == "error") {
                    let ename = err.ename.as_deref().unwrap_or("Error");
                    entry.push_str(&format!(" [ERROR: {ename}]"));
                }
                let binary_mimes: Vec<&str> = cell
                    .outputs
                    .iter()
                    .flat_map(|o| o.data.keys())
                    .filter(|mime| is_binary_mime(mime))
                    .map(String::as_str)
                    .collect();
                if !binary_mimes.is_empty() {
                    entry.push_str(&format!(" [media: {}]", binary_mimes.join(", ")));
                }
                out.push(entry);
            }
            other => {
                let sig = first_non_empty_line(&source).unwrap_or("(empty)");
                out.push(format!("[{index}] {other}: {}", single_line(sig, 120)));
            }
        }
    }

    if total > MAX_OUTLINE_CELLS {
        out.push(format!(
            "[outline capped at {MAX_OUTLINE_CELLS} of {total} cells]"
        ));
    }

    Ok(out.join("\n"))
}

fn push_header(out: &mut Vec<String>, path: &str, notebook: &RawNotebook) {
    out.push(format!("Notebook: {path}"));
    if let Some(major) = notebook.nbformat {
        let minor = notebook.nbformat_minor.unwrap_or(0);
        out.push(format!("Format: nbformat {major}.{minor}"));
    }
    if let Some(kernel) = &notebook.metadata.kernelspec {
        let label = match (&kernel.display_name, &kernel.name) {
            (Some(display), Some(name)) if display != name => format!("{display} ({name})"),
            (Some(display), _) => display.clone(),
            (None, Some(name)) => name.clone(),
            (None, None) => String::new(),
        };
        if !label.is_empty() {
            out.push(format!("Kernel: {label}"));
        }
    }
    let language = notebook
        .metadata
        .language_info
        .as_ref()
        .and_then(|info| {
            info.name.as_ref().map(|name| match &info.version {
                Some(version) if !version.is_empty() => format!("{name} {version}"),
                _ => name.clone(),
            })
        })
        .or_else(|| {
            notebook
                .metadata
                .kernelspec
                .as_ref()
                .and_then(|k| k.language.clone())
        });
    if let Some(language) = language
        && !language.is_empty()
    {
        out.push(format!("Language: {language}"));
    }
}

fn format_output(out: &mut Vec<String>, output: &RawOutput) {
    match output.output_type.as_str() {
        "stream" => {
            let stream = output.name.as_deref().unwrap_or("stream");
            let text = output.text.text_joined();
            out.push(format!("  [{stream}]"));
            if !text.is_empty() {
                push_indented(
                    out,
                    &truncate_block(&text, MAX_OUTPUT_TEXT_BYTES, "stream output"),
                );
            }
        }
        "execute_result" | "display_data" => {
            let has_plain = output.data.contains_key("text/plain");
            if let Some(plain) = output.data.get("text/plain") {
                let text = value_as_text(plain);
                if !text.is_empty() {
                    out.push("  [text/plain]".into());
                    push_indented(
                        out,
                        &truncate_block(&text, MAX_OUTPUT_TEXT_BYTES, "text/plain output"),
                    );
                }
            }
            for (mime, payload) in &output.data {
                if mime == "text/plain" {
                    continue;
                }
                if is_binary_mime(mime) {
                    let bytes = payload_byte_count(mime, payload);
                    out.push(format!("  [{mime}: {bytes} bytes omitted]"));
                } else if mime == "text/html" && has_plain {
                    let bytes = payload_byte_count(mime, payload);
                    out.push(format!("  [text/html: {bytes} bytes omitted]"));
                } else {
                    let text = render_mime_payload(mime, payload);
                    if !text.is_empty() {
                        out.push(format!("  [{mime}]"));
                        push_indented(
                            out,
                            &truncate_block(&text, MAX_OUTPUT_TEXT_BYTES, mime.as_str()),
                        );
                    }
                }
            }
        }
        "error" => {
            let ename = output.ename.as_deref().unwrap_or("Error");
            let evalue = output.evalue.as_deref().unwrap_or("");
            if evalue.is_empty() {
                out.push(format!("  [error] {ename}"));
            } else {
                out.push(format!("  [error] {ename}: {evalue}"));
            }
            for line in output.traceback.iter().take(MAX_TRACEBACK_LINES) {
                let clean = strip_ansi(line);
                for subline in clean.lines() {
                    out.push(format!("    {subline}"));
                }
            }
            if output.traceback.len() > MAX_TRACEBACK_LINES {
                out.push(format!(
                    "    [... {} more traceback entries omitted]",
                    output.traceback.len() - MAX_TRACEBACK_LINES
                ));
            }
        }
        other => {
            out.push(format!("  [output: {other}]"));
        }
    }
}

fn is_binary_mime(mime: &str) -> bool {
    let lower = mime_essence(mime);
    lower.starts_with("image/")
        || lower.starts_with("audio/")
        || lower.starts_with("video/")
        || lower == "application/pdf"
        || lower == "application/octet-stream"
}

fn is_json_mime(mime: &str) -> bool {
    let lower = mime_essence(mime);
    lower == "application/json" || lower.ends_with("+json")
}

fn mime_essence(mime: &str) -> String {
    mime.split(';')
        .next()
        .unwrap_or(mime)
        .trim()
        .to_ascii_lowercase()
}

fn render_mime_payload(mime: &str, value: &serde_json::Value) -> String {
    if is_json_mime(mime) {
        value.to_string()
    } else {
        value_as_text(value)
    }
}

fn payload_byte_count(mime: &str, value: &serde_json::Value) -> usize {
    let lower = mime_essence(mime);
    if is_json_mime(&lower) {
        return value.to_string().len();
    }
    let text = value_as_text(value);
    if lower == "image/svg+xml" || lower.starts_with("text/") {
        return text.len();
    }
    estimate_base64_bytes(&text)
}

/// Estimate decoded byte length of a base64 payload without allocating a decoded buffer.
fn estimate_base64_bytes(encoded: &str) -> usize {
    let mut non_ws = 0usize;
    let mut padding = 0usize;
    for byte in encoded.bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        non_ws += 1;
        if byte == b'=' {
            padding += 1;
        } else {
            padding = 0;
        }
    }
    let padding = padding.min(2);
    let full = (non_ws / 4) * 3;
    let rem = match non_ws % 4 {
        2 => 1,
        3 => 2,
        _ => 0,
    };
    (full + rem).saturating_sub(padding)
}

fn value_as_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(items) => {
            if items.iter().all(serde_json::Value::is_string) {
                let mut out = String::new();
                for item in items {
                    if let serde_json::Value::String(s) = item {
                        out.push_str(s);
                    }
                }
                out
            } else {
                value.to_string()
            }
        }
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn strip_ansi(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            i += 2;
            while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            continue;
        }
        if let Some(ch) = text[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn truncate_block(text: &str, limit: usize, label: &str) -> String {
    let trimmed = text.trim_end_matches('\n');
    if trimmed.len() <= limit {
        return trimmed.to_string();
    }
    let kept = prefix(trimmed, limit);
    format!(
        "{kept}\n[{label} truncated: showing {} of {} bytes]",
        kept.len(),
        trimmed.len()
    )
}

fn push_indented(out: &mut Vec<String>, text: &str) {
    for line in text.lines() {
        out.push(format!("    {line}"));
    }
}

fn first_non_empty_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).find(|line| !line.is_empty())
}

fn first_code_line(text: &str) -> Option<&str> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .or_else(|| first_non_empty_line(text))
}

fn single_line(text: &str, max_bytes: usize) -> String {
    let collapsed = text.replace(['\r', '\n'], " ");
    if collapsed.len() <= max_bytes {
        collapsed
    } else {
        format!("{}...", prefix(&collapsed, max_bytes))
    }
}
