//! RFC-4180 compliant pure-Rust CSV/TSV parser and paginated formatter.
#![forbid(unsafe_code)]

use crate::{error::ViewerError, host::MAX_DOCUMENT_BYTES};
use a206_extension_sdk::{MAX_TOOL_TEXT, prefix};

/// Maximum raw CSV/TSV file size accepted by the viewer (matches gateway `ReadFile` cap).
pub const MAX_TABLE_BYTES: usize = MAX_DOCUMENT_BYTES;
pub const DEFAULT_MAX_ROWS: i64 = 50;
pub const MAX_ROWS_LIMIT: i64 = 500;
const MAX_CELL_DISPLAY_BYTES: usize = 500;
/// Room kept for the row summary and continuation hint when budgeting output.
const CONTINUATION_RESERVE: usize = 1024;
/// Work units a scan may spend before it stops with a partial row count.
///
/// One unit approximates one unit of WASM guest fuel on the bundled build, so
/// the scan stays far below the 50,000,000 fuel an invocation may use: the
/// charges below track the measured fuel of each shape of input, and the
/// remainder is margin for compiler differences, the host reply decoding,
/// cursor validation fingerprinting (~1M fuel for a 512 KiB file) and the
/// rendered page. Any 512 KiB file of ordinary rows is scanned completely.
pub(crate) const MAX_TABLE_WORK: u64 = 25_000_000;
/// Fixed cost of validating one record outside the requested page.
const RECORD_WORK: u64 = 300;
/// Fixed cost of scanning one field, plus the extra cost of a quoted field.
const FIELD_WORK: u64 = 340;
const QUOTED_FIELD_WORK: u64 = 60;
/// Cost of scanning one byte of field content.
const BYTE_WORK: u64 = 7;
/// Extra cost of copying a field into the requested page and rendering its cell.
const COLLECT_FIELD_WORK: u64 = 7_500;
/// Cost of rendering the empty cell that pads a row shorter than the header.
const PAD_CELL_WORK: u64 = 3_000;
const COLLECT_BYTE_WORK: u64 = 60;
const CURSOR_VERSION: &str = "v1";

/// Validated continuation point at a record boundary within raw table bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResumePoint {
    /// Byte offset from the start of the raw document bytes where `row_index` begins.
    pub byte_offset: usize,
    /// Logical 0-based data row index of the record starting at `byte_offset`.
    pub row_index: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CursorContext {
    pub file_len: usize,
    pub delimiter: u8,
    pub fingerprint: u64,
}

impl CursorContext {
    fn cursor(self, byte_offset: usize, row_index: usize) -> Cursor {
        Cursor {
            byte_offset,
            row_index,
            file_len: self.file_len,
            delimiter: self.delimiter,
            fingerprint: self.fingerprint,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Cursor {
    pub byte_offset: usize,
    pub row_index: usize,
    pub file_len: usize,
    pub delimiter: u8,
    pub fingerprint: u64,
}

impl Cursor {
    pub(crate) fn encode(self) -> String {
        format!(
            "{CURSOR_VERSION}:{}:{}:{}:{:02x}:{:016x}",
            self.byte_offset, self.row_index, self.file_len, self.delimiter, self.fingerprint
        )
    }

    pub(crate) fn parse(raw: &str) -> Result<Self, ViewerError> {
        let mut parts = raw.split(':');
        let (Some(ver), Some(off), Some(row), Some(len), Some(delim), Some(fp), None) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return Err(ViewerError::InvalidCursor("malformed cursor format".into()));
        };
        if ver != CURSOR_VERSION {
            return Err(ViewerError::InvalidCursor(format!(
                "unsupported cursor version `{ver}`"
            )));
        }
        let parse_dec = |s: &str, field: &str| -> Result<usize, ViewerError> {
            if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
                return Err(ViewerError::InvalidCursor(format!("invalid {field}")));
            }
            s.parse::<usize>()
                .map_err(|_| ViewerError::InvalidCursor(format!("invalid {field}")))
        };
        let byte_offset = parse_dec(off, "byte offset")?;
        let row_index = parse_dec(row, "row index")?;
        let file_len = parse_dec(len, "file length")?;
        if delim.len() != 2 || !delim.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ViewerError::InvalidCursor("invalid delimiter".into()));
        }
        let delimiter = u8::from_str_radix(delim, 16)
            .map_err(|_| ViewerError::InvalidCursor("invalid delimiter".into()))?;
        if !is_valid_delimiter(delimiter) {
            return Err(ViewerError::InvalidCursor("invalid delimiter".into()));
        }
        if fp.len() != 16 || !fp.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ViewerError::InvalidCursor("invalid fingerprint".into()));
        }
        let fingerprint = u64::from_str_radix(fp, 16)
            .map_err(|_| ViewerError::InvalidCursor("invalid fingerprint".into()))?;
        Ok(Self {
            byte_offset,
            row_index,
            file_len,
            delimiter,
            fingerprint,
        })
    }
}

/// Fast, deterministic 64-bit content fingerprint for table continuation cursors.
///
/// Processes eight bytes per iteration so hashing a 512 KiB file stays cheap
/// inside the WASM interpreter's fuel budget. Detects changed files; it is not
/// a cryptographic digest.
pub(crate) fn table_fingerprint(bytes: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET ^ bytes.len() as u64;
    let mut pos = 0;
    while let Some(chunk) = bytes.get(pos..).and_then(<[u8]>::first_chunk::<8>) {
        hash = (hash ^ u64::from_le_bytes(*chunk)).wrapping_mul(PRIME);
        pos += 8;
    }
    if let Some(tail) = bytes.get(pos..) {
        for &byte in tail {
            hash = (hash ^ u64::from(byte)).wrapping_mul(PRIME);
        }
    }
    hash
}

/// Options for reading rows from a delimited table.
#[cfg(test)]
#[derive(Debug, Clone, Copy)]
pub struct TableOptions {
    pub start_row: usize,
    pub max_rows: usize,
    pub delimiter: u8,
}

/// Parsed summary + selected page of a delimited table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedTable {
    pub delimiter: u8,
    pub headers: Vec<String>,
    pub rows: Vec<(usize, Vec<String>)>,
    pub total_rows: usize,
    pub ragged_rows: usize,
    pub scan_truncated: bool,
    /// Logical 0-based data row index where scanning resumed from a cursor, if any.
    pub resumed_from: Option<usize>,
    /// Validated record-boundary continuation when `scan_truncated` and scanning
    /// advanced past its starting point.
    pub scan_resume: Option<ResumePoint>,
    /// Raw byte offset immediately after each row in `rows`, parallel to `rows`.
    pub(crate) row_end_offsets: Vec<usize>,
    /// File fingerprint context populated when continuation cursors may be emitted.
    pub(crate) cursor_context: Option<CursorContext>,
}

fn default_delimiter(path: &str) -> u8 {
    if path.to_ascii_lowercase().ends_with(".tsv") {
        b'\t'
    } else {
        b','
    }
}

fn is_valid_delimiter(byte: u8) -> bool {
    byte.is_ascii() && !matches!(byte, b'"' | b'\r' | b'\n')
}

fn format_delimiter_arg(path: &str, delimiter: u8) -> String {
    if delimiter == default_delimiter(path) {
        return String::new();
    }
    match delimiter {
        b'\t' => " delimiter=\"tab\"".to_string(),
        other => format!(" delimiter=\"{}\"", char::from(other)),
    }
}

/// Resolve the delimiter from an explicit argument or file extension.
pub fn resolve_delimiter(path: &str, explicit: Option<&str>) -> Result<u8, ViewerError> {
    if let Some(raw) = explicit {
        if raw.eq_ignore_ascii_case("tab") || raw == "\\t" || raw == "\t" {
            return Ok(b'\t');
        }
        let bytes = raw.as_bytes();
        if bytes.len() == 1 && is_valid_delimiter(bytes[0]) {
            return Ok(bytes[0]);
        }
        return Err(ViewerError::InvalidDelimiter(raw.into()));
    }
    Ok(default_delimiter(path))
}

/// Parse a CSV/TSV document into headers, total row count and the requested row slice.
#[cfg(test)]
pub fn parse(path: &str, bytes: &[u8], options: TableOptions) -> Result<ParsedTable, ViewerError> {
    parse_with_budget(path, bytes, options, MAX_TABLE_WORK)
}

#[cfg(test)]
pub(crate) fn parse_with_budget(
    path: &str,
    bytes: &[u8],
    options: TableOptions,
    work_budget: u64,
) -> Result<ParsedTable, ViewerError> {
    parse_with_budget_and_cursor(
        path,
        bytes,
        Some(options.start_row),
        options.max_rows,
        Some(options.delimiter),
        None,
        work_budget,
    )
}

pub(crate) fn parse_with_budget_and_cursor(
    path: &str,
    bytes: &[u8],
    explicit_start: Option<usize>,
    max_rows: usize,
    explicit_delimiter: Option<u8>,
    cursor: Option<&str>,
    work_budget: u64,
) -> Result<ParsedTable, ViewerError> {
    let parsed_cursor = cursor.map(Cursor::parse).transpose()?;
    let delimiter = explicit_delimiter
        .or_else(|| parsed_cursor.map(|c| c.delimiter))
        .unwrap_or_else(|| default_delimiter(path));
    if bytes.len() > MAX_TABLE_BYTES {
        return Err(ViewerError::TooLarge {
            path: path.into(),
            size: bytes.len(),
            limit: MAX_TABLE_BYTES,
        });
    }
    let raw_text = std::str::from_utf8(bytes).map_err(|_| ViewerError::NotText(path.into()))?;
    let (bom_len, text) = match raw_text.strip_prefix('\u{feff}') {
        Some(stripped) => (3usize, stripped),
        None => (0usize, raw_text),
    };

    let mut computed_fingerprint = None;
    if let Some(c) = parsed_cursor {
        if c.file_len != bytes.len() {
            return Err(ViewerError::InvalidCursor(
                "file size changed since the cursor was issued".into(),
            ));
        }
        if c.delimiter != delimiter {
            return Err(ViewerError::InvalidCursor(
                "delimiter does not match the cursor".into(),
            ));
        }
        if let Some(start) = explicit_start
            && start < c.row_index
        {
            return Err(ViewerError::InvalidCursor(format!(
                "cursor starts at row {}, after requested start_row {start}; omit start_row or pass start_row >= {}",
                c.row_index, c.row_index
            )));
        }
        let fp = table_fingerprint(bytes);
        if c.fingerprint != fp {
            return Err(ViewerError::InvalidCursor(
                "file contents changed since the cursor was issued".into(),
            ));
        }
        computed_fingerprint = Some(fp);
    }

    if text.is_empty() {
        if parsed_cursor.is_some() {
            return Err(ViewerError::InvalidCursor(
                "cannot resume into an empty file".into(),
            ));
        }
        return Ok(ParsedTable {
            delimiter,
            headers: Vec::new(),
            rows: Vec::new(),
            total_rows: 0,
            ragged_rows: 0,
            scan_truncated: false,
            resumed_from: None,
            scan_resume: None,
            row_end_offsets: Vec::new(),
            cursor_context: None,
        });
    }

    // Cursor validation fingerprinting is accounted for in the fuel headroom
    // outside `MAX_TABLE_WORK`, so resumed scans keep the same record budget.
    let mut parser = Rfc4180::new(path, text, delimiter, work_budget);
    let headers = match parser.next_record(1)? {
        Some(record) => record,
        None if parser.exhausted => {
            return Err(ViewerError::InvalidTable {
                path: path.into(),
                row: 1,
                reason: "the header row has too many columns to scan within the work limit".into(),
            });
        }
        None => {
            if parsed_cursor.is_some() {
                return Err(ViewerError::InvalidCursor(
                    "cannot resume into an empty file".into(),
                ));
            }
            return Ok(ParsedTable {
                delimiter,
                headers: Vec::new(),
                rows: Vec::new(),
                total_rows: 0,
                ragged_rows: 0,
                scan_truncated: false,
                resumed_from: None,
                scan_resume: None,
                row_end_offsets: Vec::new(),
                cursor_context: None,
            });
        }
    };

    let header_end = parser.pos;
    let mut total_rows = 0usize;
    let mut initial_row = 0usize;
    let mut resumed_from = None;
    if let Some(c) = parsed_cursor {
        let min_offset = bom_len + header_end;
        if c.byte_offset < min_offset || c.byte_offset > bytes.len() {
            return Err(ViewerError::InvalidCursor(
                "cursor offset lies outside the table body".into(),
            ));
        }
        let text_offset = c.byte_offset - bom_len;
        if text_offset == header_end {
            if c.row_index != 0 {
                return Err(ViewerError::InvalidCursor(
                    "cursor at start of body must have row_index 0".into(),
                ));
            }
        } else {
            if c.row_index == 0 {
                return Err(ViewerError::InvalidCursor(
                    "cursor past start of body must have row_index > 0".into(),
                ));
            }
            let prev = bytes[c.byte_offset - 1];
            if prev != b'\n' && prev != b'\r' {
                return Err(ViewerError::InvalidCursor(
                    "cursor offset is not at a record boundary".into(),
                ));
            }
            if prev == b'\r' && bytes.get(c.byte_offset) == Some(&b'\n') {
                return Err(ViewerError::InvalidCursor(
                    "cursor offset splits a CRLF line terminator".into(),
                ));
            }
        }
        parser.pos = text_offset;
        total_rows = c.row_index;
        initial_row = c.row_index;
        resumed_from = Some(c.row_index);
    }

    let start_row = explicit_start.unwrap_or(initial_row);
    let end_row = start_row.saturating_add(max_rows);
    let mut rows = Vec::new();
    let mut row_end_offsets = Vec::new();
    let mut ragged_rows = 0usize;
    let mut scan_truncated = false;
    let mut resume_pos = None;

    while !parser.is_eof() {
        if parser.work >= work_budget {
            scan_truncated = true;
            resume_pos = Some(parser.pos);
            break;
        }
        let record_start = parser.pos;
        let record_number = total_rows + 2; // 1-based including header
        let keep = total_rows >= start_row && total_rows < end_row;
        let fields_count = if keep {
            let Some(record) = parser.next_record(record_number)? else {
                if parser.exhausted {
                    resume_pos = Some(record_start);
                }
                break;
            };
            let count = record.len();
            // Rendering pads every row of the page to the header's width.
            let padding = headers.len().saturating_sub(count) as u64;
            parser.charge(padding * PAD_CELL_WORK);
            rows.push((total_rows, record));
            row_end_offsets.push(bom_len + parser.pos);
            count
        } else {
            let Some(count) = parser.skip_record(record_number)? else {
                if parser.exhausted {
                    resume_pos = Some(record_start);
                }
                break;
            };
            count
        };
        if fields_count != headers.len() {
            ragged_rows += 1;
        }
        total_rows += 1;
    }

    let scan_truncated = scan_truncated || parser.exhausted;
    let scan_resume = if scan_truncated {
        let pos = resume_pos.unwrap_or(parser.pos);
        if total_rows > initial_row && pos < text.len() {
            Some(ResumePoint {
                byte_offset: bom_len + pos,
                row_index: total_rows,
            })
        } else {
            None
        }
    } else {
        None
    };

    let cursor_context = if (scan_truncated && (scan_resume.is_some() || !rows.is_empty()))
        || (resumed_from.is_some() && !rows.is_empty())
    {
        let fp = computed_fingerprint.unwrap_or_else(|| table_fingerprint(bytes));
        Some(CursorContext {
            file_len: bytes.len(),
            delimiter,
            fingerprint: fp,
        })
    } else {
        None
    };

    Ok(ParsedTable {
        delimiter,
        headers,
        rows,
        total_rows,
        ragged_rows,
        scan_truncated,
        resumed_from,
        scan_resume,
        row_end_offsets,
        cursor_context,
    })
}

/// Parse and render a CSV/TSV file for tool output.
#[cfg(test)]
pub fn read(path: &str, bytes: &[u8], options: TableOptions) -> Result<String, ViewerError> {
    read_with_cursor(
        path,
        bytes,
        Some(options.start_row),
        options.max_rows,
        Some(options.delimiter),
        None,
    )
}

/// Parse and render a CSV/TSV file, optionally resuming from a continuation cursor.
pub fn read_with_cursor(
    path: &str,
    bytes: &[u8],
    explicit_start: Option<usize>,
    max_rows: usize,
    explicit_delimiter: Option<u8>,
    cursor: Option<&str>,
) -> Result<String, ViewerError> {
    let table = parse_with_budget_and_cursor(
        path,
        bytes,
        explicit_start,
        max_rows,
        explicit_delimiter,
        cursor,
        MAX_TABLE_WORK,
    )?;
    let start_row = explicit_start.or(table.resumed_from).unwrap_or(0);
    Ok(render_table(path, &table, start_row, table.delimiter))
}

pub(crate) fn render_table(
    path: &str,
    table: &ParsedTable,
    start_row: usize,
    delimiter: u8,
) -> String {
    let delim_label = match delimiter {
        b'\t' => "tab (\\t)".to_string(),
        b',' => "comma (,)".to_string(),
        other => format!("'{}'", char::from(other)),
    };
    let delim_arg = format_delimiter_arg(path, delimiter);

    let mut out = vec![
        format!("Table: {path}"),
        format!("Delimiter: {delim_label}"),
    ];

    if table.headers.is_empty() {
        out.push("Columns (0): (empty file)".into());
        out.push("Rows: 0".into());
        return out.join("\n");
    }

    let schema: Vec<String> = table
        .headers
        .iter()
        .enumerate()
        .map(|(i, h)| {
            let name = escape_cell(h);
            if name.is_empty() {
                format!("(col_{i})")
            } else {
                name
            }
        })
        .collect();
    out.push(format!(
        "Columns ({}): {}",
        table.headers.len(),
        schema.join(", ")
    ));

    let total_label = if table.scan_truncated {
        format!("{}+ (row count stopped at work limit)", table.total_rows)
    } else {
        table.total_rows.to_string()
    };

    if table.rows.is_empty() {
        if table.scan_truncated {
            out.push(format!(
                "Rows: {total_label} (start_row {start_row} was not reached before the scan work limit)"
            ));
            out.push(String::new());
            if let (Some(resume), Some(ctx)) = (table.scan_resume, table.cursor_context) {
                let token = ctx.cursor(resume.byte_offset, resume.row_index).encode();
                out.push(format!(
                    "[scan stopped at work limit after {} rows; pass start_row={start_row}{delim_arg} cursor=\"{token}\" to continue from row {}]",
                    table.total_rows, resume.row_index
                ));
            } else {
                out.push(format!(
                    "[scan stopped at work limit after {} rows; the record at row {} is too large to scan within the work limit]",
                    table.total_rows, table.total_rows
                ));
            }
        } else if table.total_rows == 0 {
            out.push("Rows: 0 data rows".into());
        } else {
            out.push(format!(
                "Rows: {total_label} total (start_row {start_row} is past the last row index {})",
                table.total_rows - 1
            ));
        }
        return out.join("\n");
    }

    let first_idx = table.rows.first().map_or(0, |(idx, _)| *idx);

    // Compute display column count (accommodate any wider ragged row in this slice).
    let max_cols = table
        .rows
        .iter()
        .map(|(_, r)| r.len())
        .max()
        .unwrap_or(0)
        .max(table.headers.len());

    let mut header_cells = Vec::with_capacity(max_cols + 1);
    header_cells.push("#".to_string());
    for col in 0..max_cols {
        if let Some(name) = schema.get(col) {
            header_cells.push(name.clone());
        } else {
            header_cells.push(format!("(extra_{col})"));
        }
    }
    let header_line = format!("| {} |", header_cells.join(" | "));
    let sep = vec!["---"; header_cells.len()];
    let sep_line = format!("| {} |", sep.join(" | "));

    // The tool layer cuts text longer than `MAX_TOOL_TEXT`, which would drop the
    // trailing rows and the continuation hint. Stop on a complete row inside the
    // budget instead and continue from the last row actually rendered. The first
    // row is always kept so a continuation always makes progress.
    let fixed: usize = out.iter().map(|line| line.len() + 1).sum::<usize>()
        + header_line.len()
        + sep_line.len()
        + CONTINUATION_RESERVE;
    let mut remaining = MAX_TOOL_TEXT.saturating_sub(fixed);
    let mut row_lines = Vec::with_capacity(table.rows.len());
    let mut last_idx = first_idx;
    for (row_idx, fields) in &table.rows {
        let mut cells = Vec::with_capacity(max_cols + 1);
        cells.push(row_idx.to_string());
        for col in 0..max_cols {
            let value = fields.get(col).map_or("", String::as_str);
            cells.push(escape_cell(value));
        }
        let line = format!("| {} |", cells.join(" | "));
        if !row_lines.is_empty() && line.len() + 1 > remaining {
            break;
        }
        remaining = remaining.saturating_sub(line.len() + 1);
        row_lines.push(line);
        last_idx = *row_idx + 1;
    }

    let mut rows_line = format!("Rows: {total_label} total (showing {first_idx}..{last_idx})");
    if table.ragged_rows > 0 {
        if let Some(from) = table.resumed_from {
            rows_line.push_str(&format!(
                " | {} row(s) differ from header column count (in scanned rows from row {from})",
                table.ragged_rows
            ));
        } else {
            rows_line.push_str(&format!(
                " | {} row(s) differ from header column count",
                table.ragged_rows
            ));
        }
    }
    out.push(rows_line);
    out.push(String::new());
    out.push(header_line);
    out.push(sep_line);
    out.extend(row_lines);

    if last_idx < table.total_rows || table.scan_truncated {
        out.push(String::new());
        if last_idx < table.total_rows {
            let next_offset = last_idx
                .checked_sub(first_idx + 1)
                .and_then(|idx| table.row_end_offsets.get(idx).copied());
            if (table.scan_truncated || table.resumed_from.is_some())
                && let (Some(offset), Some(ctx)) = (next_offset, table.cursor_context)
            {
                let token = ctx.cursor(offset, last_idx).encode();
                if table.scan_truncated {
                    out.push(format!(
                        "[more rows follow: pass start_row={last_idx}{delim_arg} cursor=\"{token}\" to continue (row count stopped at work limit after {} rows)]",
                        table.total_rows
                    ));
                } else {
                    out.push(format!(
                        "[more rows follow: pass start_row={last_idx}{delim_arg} cursor=\"{token}\" to continue]"
                    ));
                }
            } else {
                out.push(format!(
                    "[more rows follow: pass start_row={last_idx}{delim_arg} to continue]"
                ));
            }
        } else if let (Some(resume), Some(ctx)) = (table.scan_resume, table.cursor_context) {
            let token = ctx.cursor(resume.byte_offset, resume.row_index).encode();
            out.push(format!(
                "[scan stopped at work limit after {} rows; pass start_row={last_idx}{delim_arg} cursor=\"{token}\" to continue]",
                table.total_rows
            ));
        } else {
            out.push(format!(
                "[scan stopped at work limit after {} rows; the next record is too large to scan within the work limit]",
                table.total_rows
            ));
        }
    }

    out.join("\n")
}

fn escape_cell(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_CELL_DISPLAY_BYTES));
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '|' => out.push_str("\\|"),
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str("\\n");
            }
            '\n' => out.push_str("\\n"),
            other => out.push(other),
        }
        if out.len() >= MAX_CELL_DISPLAY_BYTES {
            let trimmed = prefix(&out, MAX_CELL_DISPLAY_BYTES).to_string();
            return format!("{trimmed}... ({} bytes)", raw.len());
        }
    }
    out
}

const LOW_BITS: u64 = 0x0101_0101_0101_0101;
const HIGH_BITS: u64 = 0x8080_8080_8080_8080;
const fn broadcast(byte: u8) -> u64 {
    LOW_BITS * byte as u64
}

/// Flags (in the high bit of each byte) the bytes of `word` equal to the byte
/// repeated in `pattern`. A borrow can mislead only bytes above a true match,
/// so the lowest flagged byte is always exact.
#[inline(always)]
fn match_bytes(word: u64, pattern: u64) -> u64 {
    let x = word ^ pattern;
    x.wrapping_sub(LOW_BITS) & !x & HIGH_BITS
}

/// Index of the first byte at or after `from` that `hits` flags in an eight
/// byte word (`is_needle` decides the sub-word tail), or `bytes.len()`.
///
/// A byte-at-a-time loop costs the WASM guest several times more fuel per
/// byte than this word-wise scan, and the closures are expanded by hand
/// because the guest build does not unroll loops.
#[inline(always)]
fn scan_words(
    bytes: &[u8],
    from: usize,
    hits: impl Fn(u64) -> u64,
    is_needle: impl Fn(u8) -> bool,
) -> usize {
    let mut pos = from;
    while let Some(chunk) = bytes.get(pos..).and_then(<[u8]>::first_chunk::<8>) {
        let flagged = hits(u64::from_le_bytes(*chunk));
        if flagged != 0 {
            // At most 63 trailing zeros, so the byte index is 0..=7.
            return pos + (flagged.trailing_zeros() / 8) as usize;
        }
        pos += 8;
    }
    bytes
        .get(pos..)
        .and_then(|tail| tail.iter().position(|&byte| is_needle(byte)))
        .map_or(bytes.len(), |offset| pos + offset)
}

/// Index of the next `"` at or after `from`, or `bytes.len()`.
pub(crate) fn find_quote(bytes: &[u8], from: usize) -> usize {
    const QUOTE: u64 = broadcast(b'"');
    scan_words(
        bytes,
        from,
        |word| match_bytes(word, QUOTE),
        |byte| byte == b'"',
    )
}

/// Index of the next delimiter, line break or `"` at or after `from`, or
/// `bytes.len()`: the end of an unquoted field.
pub(crate) fn find_field_end(bytes: &[u8], from: usize, delimiter: u8) -> usize {
    const LF: u64 = broadcast(b'\n');
    const CR: u64 = broadcast(b'\r');
    const QUOTE: u64 = broadcast(b'"');
    let delimiters = broadcast(delimiter);
    scan_words(
        bytes,
        from,
        |word| {
            match_bytes(word, delimiters)
                | match_bytes(word, LF)
                | match_bytes(word, CR)
                | match_bytes(word, QUOTE)
        },
        |byte| byte == delimiter || matches!(byte, b'\n' | b'\r' | b'"'),
    )
}

/// Where one field's content lies in the document.
struct Span {
    start: usize,
    end: usize,
    /// Quoted content holding `""` pairs that collapse to one quote.
    escaped: bool,
}

/// Streaming RFC-4180 parser over validated UTF-8 text.
struct Rfc4180<'a> {
    path: &'a str,
    text: &'a str,
    bytes: &'a [u8],
    pos: usize,
    delimiter: u8,
    work: u64,
    budget: u64,
    /// The budget ran out inside a record, which was left unfinished.
    exhausted: bool,
}

impl<'a> Rfc4180<'a> {
    fn new(path: &'a str, text: &'a str, delimiter: u8, budget: u64) -> Self {
        Self {
            path,
            text,
            bytes: text.as_bytes(),
            pos: 0,
            delimiter,
            work: 0,
            budget,
            exhausted: false,
        }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn charge(&mut self, work: u64) {
        self.work = self.work.saturating_add(work);
    }

    fn invalid(&self, row: usize, reason: &str) -> ViewerError {
        ViewerError::InvalidTable {
            path: self.path.into(),
            row,
            reason: reason.into(),
        }
    }

    /// Parse the next record into owned fields, or `None` at the end.
    fn next_record(&mut self, row: usize) -> Result<Option<Vec<String>>, ViewerError> {
        let mut fields = Vec::new();
        let record = self.read_record(row, |parser, span| {
            fields.push(parser.field_text(&span)?);
            Ok(())
        })?;
        Ok(record.map(|_| fields))
    }

    /// Validate the next record and count its fields without allocating, for
    /// rows outside the requested page. Returns `None` at the end.
    fn skip_record(&mut self, row: usize) -> Result<Option<usize>, ViewerError> {
        self.read_record(row, |_, _| Ok(()))
    }

    /// Walk the fields of one record, returning how many it has, or `None` at
    /// the end of the document or when the work budget ran out inside it.
    fn read_record(
        &mut self,
        row: usize,
        mut visit: impl FnMut(&mut Self, Span) -> Result<(), ViewerError>,
    ) -> Result<Option<usize>, ViewerError> {
        if self.is_eof() {
            return Ok(None);
        }
        self.charge(RECORD_WORK);
        let mut count = 0usize;
        loop {
            let span = self.scan_field(row)?;
            visit(self, span)?;
            count += 1;
            if !self.consume_after_field() {
                return Ok(Some(count));
            }
            if self.work >= self.budget {
                // A single record can hold hundreds of thousands of fields.
                self.exhausted = true;
                return Ok(None);
            }
        }
    }

    fn field_text(&mut self, span: &Span) -> Result<String, ViewerError> {
        self.charge(COLLECT_FIELD_WORK + (span.end - span.start) as u64 * COLLECT_BYTE_WORK);
        // Spans start and end on ASCII bytes, so they are char boundaries.
        let raw = self
            .text
            .get(span.start..span.end)
            .ok_or_else(|| ViewerError::NotText(self.path.into()))?;
        Ok(if span.escaped {
            raw.replace("\"\"", "\"")
        } else {
            raw.to_owned()
        })
    }

    /// Consume the delimiter or record terminator after a field.
    /// Returns `true` if another field follows in the same record.
    #[inline(always)]
    fn consume_after_field(&mut self) -> bool {
        match self.bytes.get(self.pos) {
            Some(&byte) if byte == self.delimiter => {
                self.pos += 1;
                true
            }
            Some(b'\r') => {
                self.pos += 1;
                if self.bytes.get(self.pos) == Some(&b'\n') {
                    self.pos += 1;
                }
                false
            }
            Some(b'\n') => {
                self.pos += 1;
                false
            }
            _ => false,
        }
    }

    /// Validate one field at `pos`, leave `pos` just after its content (and
    /// closing quote) and return where the content lies.
    fn scan_field(&mut self, row: usize) -> Result<Span, ViewerError> {
        let len = self.bytes.len();
        let begin = self.pos;
        if begin >= len {
            return Ok(Span {
                start: len,
                end: len,
                escaped: false,
            });
        }
        self.charge(FIELD_WORK);
        if self.bytes[begin] == b'"' {
            self.charge(QUOTED_FIELD_WORK);
            self.scan_quoted(row, begin)
        } else {
            let end = find_field_end(self.bytes, begin, self.delimiter);
            self.pos = end;
            self.charge((end - begin) as u64 * BYTE_WORK);
            if self.bytes.get(end) == Some(&b'"') {
                return Err(self.invalid(row, "quote character inside unquoted field"));
            }
            Ok(Span {
                start: begin,
                end,
                escaped: false,
            })
        }
    }

    fn scan_quoted(&mut self, row: usize, begin: usize) -> Result<Span, ViewerError> {
        let len = self.bytes.len();
        let start = begin + 1;
        let mut at = start;
        let mut escaped = false;
        loop {
            let quote = find_quote(self.bytes, at);
            if quote >= len {
                self.pos = len;
                self.charge((len - begin) as u64 * BYTE_WORK);
                return Err(self.invalid(row, "unclosed quoted field"));
            }
            if self.bytes.get(quote + 1) == Some(&b'"') {
                // RFC-4180 escaped quote (`""` -> `"`).
                escaped = true;
                at = quote + 2;
                continue;
            }
            self.pos = quote + 1;
            self.charge((self.pos - begin) as u64 * BYTE_WORK);
            // Closing quote must be followed by delimiter, newline, or EOF.
            if let Some(&next) = self.bytes.get(self.pos)
                && next != self.delimiter
                && next != b'\r'
                && next != b'\n'
            {
                return Err(self.invalid(row, "unexpected character after closing quote"));
            }
            return Ok(Span {
                start,
                end: quote,
                escaped,
            });
        }
    }
}
