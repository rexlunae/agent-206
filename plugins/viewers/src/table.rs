//! RFC-4180 compliant pure-Rust CSV/TSV parser and paginated formatter.
#![forbid(unsafe_code)]

use crate::{error::ViewerError, host::MAX_DOCUMENT_BYTES};
use a206_extension_sdk::{MAX_TOOL_TEXT, prefix};

/// Maximum raw CSV/TSV file size accepted by the viewer (matches gateway `ReadFile` cap).
pub const MAX_TABLE_BYTES: usize = MAX_DOCUMENT_BYTES;
pub const DEFAULT_MAX_ROWS: i64 = 50;
pub const MAX_ROWS_LIMIT: i64 = 500;
const MAX_CELL_DISPLAY_BYTES: usize = 500;
/// Approximate work budget to stay well inside the 50M WASM fuel limit
/// (accounting for MessagePack reply decoding, UTF-8 validation and formatting)
/// while allowing a full single-pass scan of any valid 512 KiB CSV/TSV file.
/// Room kept for the row summary and continuation hint when budgeting output.
const CONTINUATION_RESERVE: usize = 1024;
const WORK_BUDGET: u64 = 25_000_000;
const COLLECT_BYTE_WORK: u64 = 60;
const COLLECT_FIELD_WORK: u64 = 200;
const SKIP_BYTE_WORK: u64 = 15;
const SKIP_FIELD_WORK: u64 = 25;

/// Options for reading rows from a delimited table.
#[derive(Debug, Clone, Copy)]
pub struct TableOptions {
    pub start_row: usize,
    pub max_rows: usize,
    pub delimiter: u8,
}

/// Parsed summary + selected page of a delimited table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedTable {
    pub headers: Vec<String>,
    pub rows: Vec<(usize, Vec<String>)>,
    pub total_rows: usize,
    pub ragged_rows: usize,
    pub scan_truncated: bool,
}

/// Resolve the delimiter from an explicit argument or file extension.
pub fn resolve_delimiter(path: &str, explicit: Option<&str>) -> Result<u8, ViewerError> {
    if let Some(raw) = explicit {
        if raw.eq_ignore_ascii_case("tab") || raw == "\\t" || raw == "\t" {
            return Ok(b'\t');
        }
        let bytes = raw.as_bytes();
        if bytes.len() == 1 && bytes[0].is_ascii() && !matches!(bytes[0], b'"' | b'\r' | b'\n') {
            return Ok(bytes[0]);
        }
        return Err(ViewerError::InvalidDelimiter(raw.into()));
    }
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".tsv") {
        Ok(b'\t')
    } else {
        Ok(b',')
    }
}

/// Parse a CSV/TSV document into headers, total row count and the requested row slice.
pub fn parse(path: &str, bytes: &[u8], options: TableOptions) -> Result<ParsedTable, ViewerError> {
    parse_with_budget(path, bytes, options, WORK_BUDGET)
}

pub(crate) fn parse_with_budget(
    path: &str,
    bytes: &[u8],
    options: TableOptions,
    work_budget: u64,
) -> Result<ParsedTable, ViewerError> {
    if bytes.len() > MAX_TABLE_BYTES {
        return Err(ViewerError::TooLarge {
            path: path.into(),
            size: bytes.len(),
            limit: MAX_TABLE_BYTES,
        });
    }
    let text = std::str::from_utf8(bytes).map_err(|_| ViewerError::NotText(path.into()))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if text.is_empty() {
        return Ok(ParsedTable {
            headers: Vec::new(),
            rows: Vec::new(),
            total_rows: 0,
            ragged_rows: 0,
            scan_truncated: false,
        });
    }

    let mut parser = Rfc4180::new(path, text.as_bytes(), options.delimiter);
    let headers = match parser.next_record(1)? {
        Some(record) => record,
        None => {
            return Ok(ParsedTable {
                headers: Vec::new(),
                rows: Vec::new(),
                total_rows: 0,
                ragged_rows: 0,
                scan_truncated: false,
            });
        }
    };

    let end_row = options.start_row.saturating_add(options.max_rows);
    let mut rows = Vec::new();
    let mut total_rows = 0usize;
    let mut ragged_rows = 0usize;
    let mut scan_truncated = false;

    while !parser.is_eof() {
        if parser.work >= work_budget {
            scan_truncated = true;
            break;
        }
        let record_number = total_rows + 2; // 1-based including header
        let keep = total_rows >= options.start_row && total_rows < end_row;
        let fields_count = if keep {
            let Some(record) = parser.next_record(record_number)? else {
                break;
            };
            let count = record.len();
            rows.push((total_rows, record));
            count
        } else {
            let Some(count) = parser.skip_record(record_number)? else {
                break;
            };
            count
        };
        if fields_count != headers.len() {
            ragged_rows += 1;
        }
        total_rows += 1;
    }

    Ok(ParsedTable {
        headers,
        rows,
        total_rows,
        ragged_rows,
        scan_truncated,
    })
}

/// Parse and render a CSV/TSV file for tool output.
pub fn read(path: &str, bytes: &[u8], options: TableOptions) -> Result<String, ViewerError> {
    let table = parse(path, bytes, options)?;
    Ok(render_table(path, &table, options))
}

pub(crate) fn render_table(path: &str, table: &ParsedTable, options: TableOptions) -> String {
    let delim_label = match options.delimiter {
        b'\t' => "tab (\\t)".to_string(),
        b',' => "comma (,)".to_string(),
        other => format!("'{}'", char::from(other)),
    };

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
                "Rows: {total_label} (start_row {} was not reached before the scan work limit)",
                options.start_row
            ));
        } else if table.total_rows == 0 {
            out.push("Rows: 0 data rows".into());
        } else {
            out.push(format!(
                "Rows: {total_label} total (start_row {} is past the last row index {})",
                options.start_row,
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
        rows_line.push_str(&format!(
            " | {} row(s) differ from header column count",
            table.ragged_rows
        ));
    }
    out.push(rows_line);
    out.push(String::new());
    out.push(header_line);
    out.push(sep_line);
    out.extend(row_lines);

    if last_idx < table.total_rows || table.scan_truncated {
        out.push(String::new());
        if last_idx < table.total_rows {
            out.push(format!(
                "[more rows follow: pass start_row={last_idx} to continue]"
            ));
        } else {
            out.push(format!(
                "[scan stopped at work limit after {} rows; try start_row={last_idx} to continue]",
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

/// Streaming RFC-4180 parser over validated UTF-8 bytes.
struct Rfc4180<'a> {
    path: &'a str,
    bytes: &'a [u8],
    pos: usize,
    delimiter: u8,
    work: u64,
}

impl<'a> Rfc4180<'a> {
    fn new(path: &'a str, bytes: &'a [u8], delimiter: u8) -> Self {
        Self {
            path,
            bytes,
            pos: 0,
            delimiter,
            work: 0,
        }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn charge_bytes(&mut self, count: usize) {
        self.work = self
            .work
            .saturating_add((count as u64).saturating_mul(COLLECT_BYTE_WORK));
    }

    fn charge_field(&mut self) {
        self.work = self.work.saturating_add(COLLECT_FIELD_WORK);
    }

    fn charge_skip(&mut self, bytes: usize, fields: usize) {
        self.work = self
            .work
            .saturating_add((bytes as u64).saturating_mul(SKIP_BYTE_WORK))
            .saturating_add((fields as u64).saturating_mul(SKIP_FIELD_WORK));
    }

    fn next_record(&mut self, row: usize) -> Result<Option<Vec<String>>, ViewerError> {
        if self.is_eof() {
            return Ok(None);
        }
        let mut fields = Vec::new();
        loop {
            let field = self.parse_field(row)?;
            fields.push(field);
            if !self.consume_after_field() {
                break;
            }
        }
        Ok(Some(fields))
    }

    /// Single-pass zero-allocation RFC-4180 record skip for rows outside the
    /// requested page, validating quotes and counting fields accurately.
    fn skip_record(&mut self, row: usize) -> Result<Option<usize>, ViewerError> {
        let bytes = self.bytes;
        let len = bytes.len();
        let mut pos = self.pos;
        if pos >= len {
            return Ok(None);
        }
        let start_pos = pos;
        let delim = self.delimiter;
        let mut count = 0usize;

        loop {
            count += 1;
            if pos >= len {
                break;
            }
            if bytes[pos] == b'"' {
                pos += 1;
                let mut closed = false;
                while pos < len {
                    if bytes[pos] == b'"' {
                        pos += 1;
                        if pos < len && bytes[pos] == b'"' {
                            pos += 1;
                            continue;
                        }
                        closed = true;
                        break;
                    }
                    pos += 1;
                }
                if !closed {
                    self.pos = pos;
                    self.charge_skip(pos - start_pos, count);
                    return Err(ViewerError::InvalidTable {
                        path: self.path.into(),
                        row,
                        reason: "unclosed quoted field".into(),
                    });
                }
                if pos < len {
                    let next = bytes[pos];
                    if next == delim {
                        pos += 1;
                        continue;
                    }
                    if next == b'\r' {
                        pos += 1;
                        if pos < len && bytes[pos] == b'\n' {
                            pos += 1;
                        }
                        break;
                    }
                    if next == b'\n' {
                        pos += 1;
                        break;
                    }
                    self.pos = pos;
                    self.charge_skip(pos - start_pos, count);
                    return Err(ViewerError::InvalidTable {
                        path: self.path.into(),
                        row,
                        reason: "unexpected character after closing quote".into(),
                    });
                }
                break;
            }

            let mut had_delim = false;
            while pos < len {
                let ch = bytes[pos];
                if ch == delim {
                    pos += 1;
                    had_delim = true;
                    break;
                }
                if ch == b'\r' {
                    pos += 1;
                    if pos < len && bytes[pos] == b'\n' {
                        pos += 1;
                    }
                    self.pos = pos;
                    self.charge_skip(pos - start_pos, count);
                    return Ok(Some(count));
                }
                if ch == b'\n' {
                    pos += 1;
                    self.pos = pos;
                    self.charge_skip(pos - start_pos, count);
                    return Ok(Some(count));
                }
                if ch == b'"' {
                    self.pos = pos;
                    self.charge_skip(pos - start_pos, count);
                    return Err(ViewerError::InvalidTable {
                        path: self.path.into(),
                        row,
                        reason: "quote character inside unquoted field".into(),
                    });
                }
                pos += 1;
            }
            if !had_delim {
                break;
            }
        }
        self.pos = pos;
        self.charge_skip(pos - start_pos, count);
        Ok(Some(count))
    }

    /// Consume delimiter or record terminator after a field.
    /// Returns `true` if another field follows on the same record.
    fn consume_after_field(&mut self) -> bool {
        if self.pos >= self.bytes.len() {
            return false;
        }
        let b = self.bytes[self.pos];
        if b == self.delimiter {
            self.pos += 1;
            self.charge_bytes(1);
            return true;
        }
        if b == b'\r' {
            self.pos += 1;
            if self.pos < self.bytes.len() && self.bytes[self.pos] == b'\n' {
                self.pos += 1;
                self.charge_bytes(2);
            } else {
                self.charge_bytes(1);
            }
            return false;
        }
        if b == b'\n' {
            self.pos += 1;
            self.charge_bytes(1);
            return false;
        }
        false
    }

    fn parse_field(&mut self, row: usize) -> Result<String, ViewerError> {
        self.charge_field();
        if self.pos >= self.bytes.len() {
            return Ok(String::new());
        }
        if self.bytes[self.pos] == b'"' {
            self.parse_quoted_field(row)
        } else {
            self.parse_unquoted_field(row)
        }
    }

    fn parse_quoted_field(&mut self, row: usize) -> Result<String, ViewerError> {
        // Consume opening quote.
        self.pos += 1;
        let start = self.pos;
        let mut out = Vec::new();
        let mut seg_start = self.pos;

        while self.pos < self.bytes.len() {
            if self.bytes[self.pos] == b'"' {
                out.extend_from_slice(&self.bytes[seg_start..self.pos]);
                self.pos += 1;
                if self.pos < self.bytes.len() && self.bytes[self.pos] == b'"' {
                    // RFC-4180 escaped quote (`""` -> `"`).
                    out.push(b'"');
                    self.pos += 1;
                    seg_start = self.pos;
                    continue;
                }
                self.charge_bytes(self.pos - start + 1);
                // Closing quote must be followed by delimiter, newline, or EOF.
                if self.pos < self.bytes.len() {
                    let next = self.bytes[self.pos];
                    if next != self.delimiter && next != b'\r' && next != b'\n' {
                        return Err(ViewerError::InvalidTable {
                            path: self.path.into(),
                            row,
                            reason: "unexpected character after closing quote".into(),
                        });
                    }
                }
                return String::from_utf8(out).map_err(|_| ViewerError::NotText(self.path.into()));
            }
            self.pos += 1;
        }
        self.charge_bytes(self.pos - start + 1);
        Err(ViewerError::InvalidTable {
            path: self.path.into(),
            row,
            reason: "unclosed quoted field".into(),
        })
    }

    fn parse_unquoted_field(&mut self, row: usize) -> Result<String, ViewerError> {
        let start = self.pos;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == self.delimiter || b == b'\r' || b == b'\n' {
                break;
            }
            if b == b'"' {
                return Err(ViewerError::InvalidTable {
                    path: self.path.into(),
                    row,
                    reason: "quote character inside unquoted field".into(),
                });
            }
            self.pos += 1;
        }
        self.charge_bytes(self.pos - start);
        let slice = &self.bytes[start..self.pos];
        let s = std::str::from_utf8(slice).map_err(|_| ViewerError::NotText(self.path.into()))?;
        Ok(s.to_string())
    }
}
