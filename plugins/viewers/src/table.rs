//! RFC-4180 compliant pure-Rust CSV/TSV parser and paginated formatter.
#![forbid(unsafe_code)]

use crate::error::ViewerError;
use a206_extension_sdk::prefix;

/// Maximum raw CSV/TSV file size accepted by the viewer.
pub const MAX_TABLE_BYTES: usize = 4 * 1024 * 1024;
pub const DEFAULT_MAX_ROWS: i64 = 50;
pub const MAX_ROWS_LIMIT: i64 = 500;
const MAX_CELL_DISPLAY_BYTES: usize = 500;
/// Approximate work budget to stay well inside the 50M WASM fuel limit
/// (accounting for MessagePack reply decoding, UTF-8 validation and formatting).
const WORK_BUDGET: u64 = 15_000_000;
const BYTE_WORK: u64 = 120;
const FIELD_WORK: u64 = 400;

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
        if parser.work >= WORK_BUDGET {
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
        return Ok(out.join("\n"));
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
        format!("{}+ (row count stopped at fuel bound)", table.total_rows)
    } else {
        table.total_rows.to_string()
    };

    if table.rows.is_empty() {
        if table.total_rows == 0 {
            out.push("Rows: 0 data rows".into());
        } else {
            out.push(format!(
                "Rows: {total_label} total (start_row {} is past the last row index {})",
                options.start_row,
                table.total_rows - 1
            ));
        }
        return Ok(out.join("\n"));
    }

    let first_idx = table.rows.first().map_or(0, |(idx, _)| *idx);
    let last_idx = table.rows.last().map_or(0, |(idx, _)| *idx + 1);
    let mut rows_line = format!("Rows: {total_label} total (showing {first_idx}..{last_idx})");
    if table.ragged_rows > 0 {
        rows_line.push_str(&format!(
            " | {} row(s) differ from header column count",
            table.ragged_rows
        ));
    }
    out.push(rows_line);
    out.push(String::new());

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
    out.push(format!("| {} |", header_cells.join(" | ")));
    let sep = vec!["---"; header_cells.len()];
    out.push(format!("| {} |", sep.join(" | ")));

    for (row_idx, fields) in &table.rows {
        let mut cells = Vec::with_capacity(max_cols + 1);
        cells.push(row_idx.to_string());
        for col in 0..max_cols {
            let value = fields.get(col).map_or("", String::as_str);
            cells.push(escape_cell(value));
        }
        out.push(format!("| {} |", cells.join(" | ")));
    }

    if last_idx < table.total_rows || table.scan_truncated {
        out.push(String::new());
        out.push(format!(
            "[more rows follow: pass start_row={last_idx} to continue]"
        ));
    }

    Ok(out.join("\n"))
}

fn escape_cell(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_CELL_DISPLAY_BYTES));
    for ch in raw.chars() {
        match ch {
            '|' => out.push_str("\\|"),
            '\r' => {}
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
            .saturating_add((count as u64).saturating_mul(BYTE_WORK));
    }

    fn charge_field(&mut self) {
        self.work = self.work.saturating_add(FIELD_WORK);
    }

    fn next_record(&mut self, row: usize) -> Result<Option<Vec<String>>, ViewerError> {
        if self.is_eof() {
            return Ok(None);
        }
        let mut fields = Vec::new();
        loop {
            let field = self.parse_field(row, true)?;
            fields.push(field.unwrap_or_default());
            if !self.consume_after_field() {
                break;
            }
        }
        Ok(Some(fields))
    }

    fn skip_record(&mut self, row: usize) -> Result<Option<usize>, ViewerError> {
        if self.is_eof() {
            return Ok(None);
        }
        let mut count = 0usize;
        loop {
            let _ = self.parse_field(row, false)?;
            count += 1;
            if !self.consume_after_field() {
                break;
            }
        }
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

    fn parse_field(&mut self, row: usize, collect: bool) -> Result<Option<String>, ViewerError> {
        self.charge_field();
        if self.pos >= self.bytes.len() {
            return Ok(collect.then(String::new));
        }
        if self.bytes[self.pos] == b'"' {
            self.parse_quoted_field(row, collect)
        } else {
            self.parse_unquoted_field(row, collect)
        }
    }

    fn parse_quoted_field(
        &mut self,
        row: usize,
        collect: bool,
    ) -> Result<Option<String>, ViewerError> {
        // Consume opening quote.
        self.pos += 1;
        let start = self.pos;
        let mut out = collect.then(Vec::new);
        let mut seg_start = self.pos;

        while self.pos < self.bytes.len() {
            if self.bytes[self.pos] == b'"' {
                if let Some(buf) = out.as_mut() {
                    buf.extend_from_slice(&self.bytes[seg_start..self.pos]);
                }
                self.pos += 1;
                if self.pos < self.bytes.len() && self.bytes[self.pos] == b'"' {
                    // RFC-4180 escaped quote (`""` -> `"`).
                    if let Some(buf) = out.as_mut() {
                        buf.push(b'"');
                    }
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
                return match out {
                    Some(buf) => String::from_utf8(buf)
                        .map(Some)
                        .map_err(|_| ViewerError::NotText(self.path.into())),
                    None => Ok(None),
                };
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

    fn parse_unquoted_field(
        &mut self,
        row: usize,
        collect: bool,
    ) -> Result<Option<String>, ViewerError> {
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
        if collect {
            let slice = &self.bytes[start..self.pos];
            let s =
                std::str::from_utf8(slice).map_err(|_| ViewerError::NotText(self.path.into()))?;
            Ok(Some(s.to_string()))
        } else {
            Ok(None)
        }
    }
}
