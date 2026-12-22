#![forbid(unsafe_code)]

use crate::{
    error::ViewerError,
    host::{Host, MAX_DOCUMENT_BYTES},
    notebook,
    panel::{self, CSV_GLOB, NOTEBOOK_GLOB, PDF_GLOB, REFRESH_BUTTON, TSV_GLOB},
    pdf, table, tools,
};
use a206_extension_sdk::{
    Args, EntryKind, FindResult, FoundEntry, GuestError, HostErrorCode, HostFailure, Node, Tone,
    UiEvent, Value, excerpt,
};
use std::collections::BTreeMap;

struct MemHost {
    files: BTreeMap<String, Vec<u8>>,
    find_results: BTreeMap<String, FindResult>,
    deny: bool,
    find_calls: Vec<(String, String, u32)>,
}

impl MemHost {
    fn new() -> Self {
        Self {
            files: BTreeMap::new(),
            find_results: BTreeMap::new(),
            deny: false,
            find_calls: Vec::new(),
        }
    }

    fn with_file(mut self, path: &str, bytes: impl Into<Vec<u8>>) -> Self {
        self.files.insert(path.into(), bytes.into());
        self
    }

    fn with_found(mut self, glob: &str, entries: Vec<FoundEntry>, truncated: bool) -> Self {
        self.find_results
            .insert(glob.into(), FindResult { entries, truncated });
        self
    }
}

impl Host for MemHost {
    fn read_file(&mut self, path: &str) -> Result<Vec<u8>, HostFailure> {
        if self.deny {
            return Err(HostFailure {
                code: HostErrorCode::Denied,
                message: "read_workspace not granted".into(),
            });
        }
        self.files.get(path).cloned().ok_or_else(|| HostFailure {
            code: HostErrorCode::NotFound,
            message: format!("no such file: {path}"),
        })
    }

    fn find(
        &mut self,
        path: &str,
        glob: &str,
        max_results: u32,
    ) -> Result<FindResult, HostFailure> {
        self.find_calls
            .push((path.into(), glob.into(), max_results));
        if self.deny {
            return Err(HostFailure {
                code: HostErrorCode::Denied,
                message: "read_workspace not granted".into(),
            });
        }
        Ok(self.find_results.get(glob).cloned().unwrap_or_default())
    }
}

fn args(pairs: &[(&str, Value)]) -> Args {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), v.clone()))
        .collect()
}

// ---------------------------------------------------------------------------
// Notebook tests
// ---------------------------------------------------------------------------

fn sample_notebook_json() -> Vec<u8> {
    // 12 base64 chars with 1 padding '=' -> 8 decoded bytes ("12345678").
    let png_b64 = "MTIzNDU2Nzg=";
    serde_json::to_vec(&serde_json::json!({
        "nbformat": 4,
        "nbformat_minor": 5,
        "metadata": {
            "kernelspec": {
                "display_name": "Python 3 (ipykernel)",
                "language": "python",
                "name": "python3"
            },
            "language_info": {
                "name": "python",
                "version": "3.12.1"
            }
        },
        "cells": [
            {
                "cell_type": "markdown",
                "source": ["# Experiment Analysis\n", "## Setup\n", "Notes here."],
                "attachments": {
                    "diagram.png": {
                        "image/png": png_b64
                    }
                }
            },
            {
                "cell_type": "code",
                "execution_count": 1,
                "source": ["# load data\n", "import math\n", "print(math.pi)\n"],
                "outputs": [
                    {
                        "output_type": "stream",
                        "name": "stdout",
                        "text": ["3.14159\n"]
                    },
                    {
                        "output_type": "display_data",
                        "data": {
                            "text/plain": "<Figure size 640x480>",
                            "image/png": png_b64
                        }
                    }
                ]
            },
            {
                "cell_type": "code",
                "execution_count": 2,
                "source": "1 / 0",
                "outputs": [
                    {
                        "output_type": "error",
                        "ename": "ZeroDivisionError",
                        "evalue": "division by zero",
                        "traceback": [
                            "\u{001b}[0;31mZeroDivisionError\u{001b}[0m: division by zero"
                        ]
                    }
                ]
            },
            {
                "cell_type": "raw",
                "source": "raw LaTeX block"
            }
        ]
    }))
    .unwrap()
}

#[test]
fn notebook_read_renders_metadata_cells_outputs_and_strips_base64() {
    let mut host = MemHost::new().with_file("analysis.ipynb", sample_notebook_json());
    let text = tools::notebook_read(
        &mut host,
        &args(&[("path", Value::Str("analysis.ipynb".into()))]),
    )
    .unwrap();

    assert!(text.contains("Notebook: analysis.ipynb"));
    assert!(text.contains("Format: nbformat 4.5"));
    assert!(text.contains("Kernel: Python 3 (ipykernel) (python3)"));
    assert!(text.contains("Language: python 3.12.1"));
    assert!(text.contains("Cells: 4 (showing 0..4)"));
    assert!(text.contains("--- Cell [0] markdown ---"));
    assert!(text.contains("[attachment diagram.png (image/png): 8 bytes omitted]"));
    assert!(text.contains("--- Cell [1] code (exec: 1) ---"));
    assert!(text.contains("[stdout]"));
    assert!(text.contains("3.14159"));
    assert!(text.contains("[image/png: 8 bytes omitted]"));
    // Base64 payload must NOT leak into output.
    assert!(!text.contains("MTIzNDU2Nzg="));
    // ANSI codes stripped from error traceback.
    assert!(text.contains("[error] ZeroDivisionError: division by zero"));
    assert!(text.contains("    ZeroDivisionError: division by zero"));
    assert!(!text.contains("\u{001b}["));
    assert!(text.contains("--- Cell [3] raw ---"));
}

#[test]
fn notebook_read_supports_cell_pagination_and_omitting_outputs() {
    let mut host = MemHost::new().with_file("analysis.ipynb", sample_notebook_json());
    let text = tools::notebook_read(
        &mut host,
        &args(&[
            ("path", Value::Str("analysis.ipynb".into())),
            ("start_cell", Value::Int(1)),
            ("max_cells", Value::Int(1)),
            ("include_outputs", Value::Bool(false)),
        ]),
    )
    .unwrap();

    assert!(text.contains("Cells: 4 (showing 1..2)"));
    assert!(text.contains("--- Cell [1] code (exec: 1) ---"));
    assert!(!text.contains("--- Cell [0]"));
    assert!(!text.contains("--- Cell [2]"));
    assert!(!text.contains("Outputs:"));
    assert!(text.contains("start_cell=2"));
}

#[test]
fn notebook_outline_summarizes_headings_signatures_and_errors() {
    let mut host = MemHost::new().with_file("analysis.ipynb", sample_notebook_json());
    let text = tools::notebook_outline(
        &mut host,
        &args(&[("path", Value::Str("analysis.ipynb".into()))]),
    )
    .unwrap();

    assert!(text.contains("Cells: 4 (code: 2, markdown: 1, raw: 1) | errors: 1 cell(s)"));
    assert!(text.contains("[0] markdown: # Experiment Analysis / ## Setup"));
    assert!(text.contains("[1] code [in 1] (3 lines): import math [media: image/png]"));
    assert!(text.contains("[2] code [in 2] (1 lines): 1 / 0 [ERROR: ZeroDivisionError]"));
    assert!(text.contains("[3] raw: raw LaTeX block"));
}

#[test]
fn notebook_rejects_malformed_json_and_missing_cells() {
    let bad_json = notebook::read(
        "broken.ipynb",
        b"{not json",
        notebook::ReadOptions {
            start_cell: 0,
            max_cells: 10,
            include_outputs: true,
        },
    )
    .unwrap_err();
    assert_eq!(bad_json.code(), "invalid_notebook");

    let missing_cells = notebook::outline("empty.ipynb", br#"{"nbformat": 4}"#).unwrap_err();
    assert_eq!(missing_cells.code(), "invalid_notebook");

    let empty_type = notebook::outline(
        "empty_type.ipynb",
        br#"{"cells":[{"cell_type":"  ","source":""}]}"#,
    )
    .unwrap_err();
    assert_eq!(empty_type.code(), "invalid_notebook");
}

#[test]
fn notebook_read_preserves_json_structure_for_json_mime_outputs() {
    let nb = serde_json::to_vec(&serde_json::json!({
        "nbformat": 4,
        "nbformat_minor": 5,
        "cells": [
            {
                "cell_type": "code",
                "execution_count": 1,
                "source": "display(JSON([1, 2]))",
                "outputs": [
                    {
                        "output_type": "display_data",
                        "data": {
                            "text/plain": ["line one\n", "line two"],
                            "application/json": [1, 2],
                            "application/vnd.custom+json; charset=utf-8": {
                                "items": ["alpha", "beta"]
                            }
                        }
                    },
                    {
                        "output_type": "display_data",
                        "data": {
                            "application/json": ["first", "second"]
                        }
                    }
                ]
            }
        ]
    }))
    .unwrap();

    let rendered = notebook::read(
        "json_outputs.ipynb",
        &nb,
        notebook::ReadOptions {
            start_cell: 0,
            max_cells: 10,
            include_outputs: true,
        },
    )
    .unwrap();

    // Multiline text/plain still concatenates lines.
    assert!(
        rendered.contains("    line one\n    line two"),
        "{rendered}"
    );
    // application/json arrays preserve valid JSON structure instead of concatenating elements.
    assert!(
        rendered.contains("  [application/json]\n    [1,2]"),
        "{rendered}"
    );
    assert!(
        rendered.contains("  [application/json]\n    [\"first\",\"second\"]"),
        "{rendered}"
    );
    assert!(!rendered.contains("    12\n"), "{rendered}");
    assert!(!rendered.contains("    firstsecond"), "{rendered}");
    // +json vendor MIME types also serialize as JSON.
    assert!(
        rendered.contains(
            "  [application/vnd.custom+json; charset=utf-8]\n    {\"items\":[\"alpha\",\"beta\"]}"
        ),
        "{rendered}"
    );
}

// ---------------------------------------------------------------------------
// Table (CSV / TSV) tests
// ---------------------------------------------------------------------------

#[test]
fn table_read_parses_rfc4180_quotes_commas_newlines_and_escapes() {
    let csv = concat!(
        "\u{feff}id,name,notes\r\n",
        "1,\"Ada, Countess of Lovelace\",\"Line 1\nLine 2 with \"\"quotes\"\"\"\r\n",
        "2,\"Grace | Hopper\",\"Simple note\"\r\n",
        "3,Alan,Turing\r\n",
    );
    let parsed = table::parse(
        "people.csv",
        csv.as_bytes(),
        table::TableOptions {
            start_row: 0,
            max_rows: 10,
            delimiter: b',',
        },
    )
    .unwrap();

    assert_eq!(parsed.headers, vec!["id", "name", "notes"]);
    assert_eq!(parsed.total_rows, 3);
    assert_eq!(parsed.ragged_rows, 0);
    assert_eq!(
        parsed.rows[0],
        (
            0,
            vec![
                "1".into(),
                "Ada, Countess of Lovelace".into(),
                "Line 1\nLine 2 with \"quotes\"".into(),
            ]
        )
    );

    let mut host = MemHost::new().with_file("people.csv", csv.as_bytes());
    let rendered = tools::table_read(
        &mut host,
        &args(&[
            ("path", Value::Str("people.csv".into())),
            ("start_row", Value::Int(1)),
            ("max_rows", Value::Int(1)),
        ]),
    )
    .unwrap();
    assert!(rendered.contains("Delimiter: comma (,)"));
    assert!(rendered.contains("Columns (3): id, name, notes"));
    assert!(rendered.contains("Rows: 3 total (showing 1..2)"));
    assert!(rendered.contains("| 1 | 2 | Grace \\| Hopper | Simple note |"));
    assert!(rendered.contains("start_row=2"));
}

#[test]
fn table_read_autodetects_tsv_and_handles_custom_delimiter() {
    let tsv = "col_a\tcol_b\n10\t20\n30\t40\n";
    let mut host = MemHost::new()
        .with_file("metrics.tsv", tsv.as_bytes())
        .with_file("semi.csv", b"a;b\n1;2\n");

    let rendered = tools::table_read(
        &mut host,
        &args(&[("path", Value::Str("metrics.tsv".into()))]),
    )
    .unwrap();
    assert!(rendered.contains("Delimiter: tab (\\t)"));
    assert!(rendered.contains("Columns (2): col_a, col_b"));
    assert!(rendered.contains("| 0 | 10 | 20 |"));

    let semi = tools::table_read(
        &mut host,
        &args(&[
            ("path", Value::Str("semi.csv".into())),
            ("delimiter", Value::Str(";".into())),
        ]),
    )
    .unwrap();
    assert!(semi.contains("Delimiter: ';'"));
    assert!(semi.contains("| 0 | 1 | 2 |"));

    let bad_delim = tools::table_read(
        &mut host,
        &args(&[
            ("path", Value::Str("semi.csv".into())),
            ("delimiter", Value::Str("\"".into())),
        ]),
    )
    .unwrap_err();
    assert_eq!(bad_delim.code(), "invalid_argument");
}

#[test]
fn table_rejects_malformed_quotes_and_non_utf8() {
    let unclosed = table::parse(
        "bad.csv",
        b"a,b\n\"unclosed,2\n",
        table::TableOptions {
            start_row: 0,
            max_rows: 10,
            delimiter: b',',
        },
    )
    .unwrap_err();
    assert_eq!(unclosed.code(), "invalid_table");

    let stray = table::parse(
        "bad2.csv",
        b"a,b\n\"ok\"junk,2\n",
        table::TableOptions {
            start_row: 0,
            max_rows: 10,
            delimiter: b',',
        },
    )
    .unwrap_err();
    assert_eq!(stray.code(), "invalid_table");

    let non_utf8 = table::parse(
        "bin.csv",
        &[0xff, 0xfe, 0x00],
        table::TableOptions {
            start_row: 0,
            max_rows: 10,
            delimiter: b',',
        },
    )
    .unwrap_err();
    assert_eq!(non_utf8.code(), "not_text");
}

#[test]
fn table_read_preserves_standalone_cr_and_collapses_crlf_in_quoted_cells() {
    let csv = concat!(
        "kind,body\n",
        "cr,\"first\rsecond\"\n",
        "lf,\"line1\nline2\"\n",
        "crlf,\"win1\r\nwin2\"\n",
        "mixed,\"a\r\r\nb\"\n",
    );
    let rendered = table::read(
        "breaks.csv",
        csv.as_bytes(),
        table::TableOptions {
            start_row: 0,
            max_rows: 10,
            delimiter: b',',
        },
    )
    .unwrap();

    assert!(
        rendered.contains("| 0 | cr | first\\nsecond |"),
        "{rendered}"
    );
    assert!(
        rendered.contains("| 1 | lf | line1\\nline2 |"),
        "{rendered}"
    );
    assert!(
        rendered.contains("| 2 | crlf | win1\\nwin2 |"),
        "{rendered}"
    );
    assert!(
        !rendered.contains("win1\\n\\nwin2"),
        "CRLF must collapse to a single break: {rendered}"
    );
    assert!(
        rendered.contains("| 3 | mixed | a\\n\\nb |"),
        "standalone CR followed by CRLF should preserve two breaks: {rendered}"
    );
}

#[test]
fn table_read_reaches_rows_across_entire_512kib_csv() {
    // 10,000 rows fit cleanly under the 512 KiB gateway limit (~320 KiB) and used to
    // stop at row 2,852 before reaching later continuations.
    let mut csv = String::from("a,b,c\n");
    for i in 0..10_000 {
        csv.push_str(&format!("{i},\"row {i}, quoted\",value_{i}\n"));
    }
    assert!(csv.len() <= MAX_DOCUMENT_BYTES);

    let mid = table::read(
        "big.csv",
        csv.as_bytes(),
        table::TableOptions {
            start_row: 2852,
            max_rows: 3,
            delimiter: b',',
        },
    )
    .unwrap();
    assert!(
        mid.contains("Rows: 10000 total (showing 2852..2855)"),
        "{mid}"
    );
    assert!(
        mid.contains("| 2852 | 2852 | row 2852, quoted | value_2852 |"),
        "{mid}"
    );
    assert!(mid.contains("pass start_row=2855 to continue"), "{mid}");

    let tail = table::read(
        "big.csv",
        csv.as_bytes(),
        table::TableOptions {
            start_row: 9998,
            max_rows: 10,
            delimiter: b',',
        },
    )
    .unwrap();
    assert!(
        tail.contains("Rows: 10000 total (showing 9998..10000)"),
        "{tail}"
    );
    assert!(
        tail.contains("| 9999 | 9999 | row 9999, quoted | value_9999 |"),
        "{tail}"
    );
    assert!(!tail.contains("more rows follow"), "{tail}");
}

#[test]
fn table_scanners_find_the_first_special_byte_like_a_byte_loop() {
    // Deterministic pseudo-random buffers dense in the bytes the scanners look for,
    // in every alignment, including bytes just above and below each needle.
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let alphabet = *b",;\"\r\nax\x00\x01\x7f\x80\xff\x09\x0b\x23\x2b\x2d";
    for &delimiter in b",\t;" {
        for len in 0..40usize {
            for _ in 0..24 {
                let bytes: Vec<u8> = (0..len)
                    .map(|_| {
                        state ^= state << 13;
                        state ^= state >> 7;
                        state ^= state << 17;
                        alphabet[(state % alphabet.len() as u64) as usize]
                    })
                    .collect();
                for from in 0..=len + 1 {
                    let naive_field_end = bytes
                        .get(from..)
                        .and_then(|tail| {
                            tail.iter()
                                .position(|&b| b == delimiter || matches!(b, b'\r' | b'\n' | b'"'))
                        })
                        .map_or(len, |i| from + i);
                    assert_eq!(
                        table::find_field_end(&bytes, from, delimiter),
                        naive_field_end,
                        "field end from {from} in {bytes:?}"
                    );
                    let naive_quote = bytes
                        .get(from..)
                        .and_then(|tail| tail.iter().position(|&b| b == b'"'))
                        .map_or(len, |i| from + i);
                    assert_eq!(
                        table::find_quote(&bytes, from),
                        naive_quote,
                        "quote from {from} in {bytes:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn table_scan_stops_inside_a_record_that_exhausts_the_work_budget() {
    // One record of 100,000 empty fields is a single `skip_record`/`next_record`
    // call: the budget must be honoured between its fields, not only between rows.
    let csv = format!("a\n{}\nb\n", ",".repeat(100_000));
    for start_row in [0usize, 10] {
        let options = table::TableOptions {
            start_row,
            max_rows: 5,
            delimiter: b',',
        };
        let parsed =
            table::parse_with_budget("wide.csv", csv.as_bytes(), options, 200_000).unwrap();
        assert!(parsed.scan_truncated, "start_row {start_row}");
        assert_eq!(parsed.total_rows, 0, "an unfinished record is not counted");
        assert!(parsed.rows.is_empty());
    }
    let whole = table::parse(
        "wide.csv",
        csv.as_bytes(),
        table::TableOptions {
            start_row: 0,
            max_rows: 5,
            delimiter: b',',
        },
    )
    .unwrap();
    assert!(whole.scan_truncated);
}

#[test]
fn table_header_wider_than_the_work_budget_is_reported_not_truncated_silently() {
    let csv = format!("{}a\n1\n", "a,".repeat(50_000));
    let error = table::parse_with_budget(
        "wide.csv",
        csv.as_bytes(),
        table::TableOptions {
            start_row: 0,
            max_rows: 5,
            delimiter: b',',
        },
        100_000,
    )
    .unwrap_err();
    assert!(
        matches!(&error, ViewerError::InvalidTable { row: 1, .. }),
        "{error:?}"
    );
}

#[test]
fn table_scan_budget_covers_a_full_512kib_file_of_ordinary_rows() {
    let mut csv = String::from("a,b,c\n");
    for i in 0.. {
        let row = format!("{i},\"row {i}, quoted\",value_{i}\n");
        if csv.len() + row.len() > MAX_DOCUMENT_BYTES {
            break;
        }
        csv.push_str(&row);
    }
    let parsed = table::parse(
        "full.csv",
        csv.as_bytes(),
        table::TableOptions {
            start_row: 0,
            max_rows: 5,
            delimiter: b',',
        },
    )
    .unwrap();
    assert!(!parsed.scan_truncated);
    assert_eq!(parsed.total_rows, csv.lines().count() - 1);

    // Records of nothing but a newline cost far more per byte than ordinary rows,
    // so a file of them must stop at the work limit instead.
    let blank = format!("a\n{}", "\n".repeat(MAX_DOCUMENT_BYTES - 2));
    let parsed = table::parse(
        "blank.csv",
        blank.as_bytes(),
        table::TableOptions {
            start_row: 0,
            max_rows: 5,
            delimiter: b',',
        },
    )
    .unwrap();
    assert!(parsed.scan_truncated);
}

#[test]
fn table_read_distinguishes_unscanned_rows_from_out_of_range_when_truncated() {
    let mut csv = String::from("a,b\n");
    for i in 0..200 {
        csv.push_str(&format!("{i},val_{i}\n"));
    }

    // Force truncation after a few rows using a tight work budget.
    let opts_past = table::TableOptions {
        start_row: 150,
        max_rows: 5,
        delimiter: b',',
    };
    let parsed_past =
        table::parse_with_budget("cut.csv", csv.as_bytes(), opts_past, 40_000).unwrap();
    assert!(parsed_past.scan_truncated);
    assert!(parsed_past.rows.is_empty());
    let rendered_past = table::render_table(
        "cut.csv",
        &parsed_past,
        opts_past.start_row,
        opts_past.delimiter,
    );
    assert!(
        rendered_past.contains("was not reached before the scan work limit"),
        "{rendered_past}"
    );
    assert!(
        !rendered_past.contains("past the last row index"),
        "{rendered_past}"
    );
    assert!(
        rendered_past.contains(&format!(
            "[scan stopped at work limit after {} rows; pass start_row=150 cursor=\"v1:",
            parsed_past.total_rows
        )),
        "{rendered_past}"
    );

    // When the returned page ends right at the truncation boundary, keep the partial-count
    // warning and emit a validated continuation cursor so the caller can resume without
    // rescanning the prefix.
    let opts_edge = table::TableOptions {
        start_row: 0,
        max_rows: 500,
        delimiter: b',',
    };
    let parsed_edge =
        table::parse_with_budget("cut.csv", csv.as_bytes(), opts_edge, 40_000).unwrap();
    assert!(parsed_edge.scan_truncated);
    let rendered_edge = table::render_table(
        "cut.csv",
        &parsed_edge,
        opts_edge.start_row,
        opts_edge.delimiter,
    );
    assert!(
        rendered_edge.contains(&format!(
            "[scan stopped at work limit after {} rows; pass start_row={} cursor=\"v1:",
            parsed_edge.total_rows, parsed_edge.total_rows
        )),
        "{rendered_edge}"
    );
}

#[test]
fn table_read_continuation_reaches_rows_after_truncated_large_page() {
    // 55 rows of ~9,000 bytes each fit under the 512 KiB cap. Collecting rows from row 0
    // exhausts the work budget before row 50, but skipping those collected rows in the
    // follow-up request is cheaper and reaches all remaining rows.
    let payload = "x".repeat(8_990);
    let mut csv = String::from("blob\n");
    for i in 0..55 {
        csv.push_str(&format!("row{i:02}_{payload}\n"));
    }
    assert!(csv.len() <= MAX_DOCUMENT_BYTES);

    let first = table::read(
        "wide_rows.csv",
        csv.as_bytes(),
        table::TableOptions {
            start_row: 0,
            max_rows: 50,
            delimiter: b',',
        },
    )
    .unwrap();
    assert!(
        first.contains("+ (row count stopped at work limit)"),
        "{first}"
    );
    let marker = "pass start_row=";
    let start_pos = first
        .find(marker)
        .unwrap_or_else(|| panic!("missing continuation hint:\n{first}"))
        + marker.len();
    let next_row: usize = first[start_pos..]
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let cursor_marker = "cursor=\"";
    let cursor_start = first
        .find(cursor_marker)
        .unwrap_or_else(|| panic!("missing cursor token:\n{first}"))
        + cursor_marker.len();
    let cursor = first[cursor_start..].split('"').next().unwrap();
    assert!(
        next_row > 0 && next_row < 55,
        "unexpected next_row={next_row}"
    );

    let second = table::read_with_cursor(
        "wide_rows.csv",
        csv.as_bytes(),
        Some(next_row),
        50,
        Some(b','),
        Some(cursor),
    )
    .unwrap();
    assert!(
        second.contains(&format!("Rows: 55 total (showing {next_row}..55)")),
        "{second}"
    );
    assert!(second.contains("| 54 | row54_"), "{second}");
    assert!(!second.contains("work limit"), "{second}");
}

#[test]
fn table_read_page_over_tool_byte_cap_continues_from_last_returned_row() {
    // Nine 1,000-byte fields per row render to ~4.7 KB each, so the 47 rows collected
    // before the scan work limit exceed the tool byte cap.
    let field = "y".repeat(1_000);
    let mut csv = String::from("a,b,c,d,e,f,g,h,i\n");
    for _ in 0..55 {
        csv.push_str(&[field.as_str(); 9].join(","));
        csv.push('\n');
    }
    assert!(csv.len() <= MAX_DOCUMENT_BYTES);
    let mut host = MemHost::new().with_file("wide.csv", csv.as_bytes());
    let mut next_row = 0usize;
    let mut seen = Vec::new();
    for _ in 0..40 {
        let text = excerpt(
            tools::table_read(
                &mut host,
                &args(&[
                    ("path", Value::Str("wide.csv".into())),
                    ("start_row", Value::Int(next_row as i64)),
                ]),
            )
            .unwrap(),
        );
        assert!(!text.contains("[truncated:"), "tool cut the response");
        let first_row = text
            .lines()
            .filter_map(|l| {
                l.strip_prefix("| ")?
                    .split(' ')
                    .next()?
                    .parse::<usize>()
                    .ok()
            })
            .next()
            .unwrap_or_else(|| panic!("no rows rendered at start_row={next_row}"));
        assert_eq!(first_row, next_row, "page must start where requested");
        let showing = text
            .split("(showing ")
            .nth(1)
            .and_then(|r| r.split(')').next())
            .unwrap();
        let (_, end) = showing.split_once("..").unwrap();
        let end: usize = end.parse().unwrap();
        let rendered_rows = text
            .lines()
            .filter(|l| l.starts_with("| ") && l.contains(&field[..100]))
            .count();
        assert_eq!(
            rendered_rows,
            end - next_row,
            "rows in range must all be present"
        );
        seen.extend(next_row..end);
        if !text.contains("start_row=") {
            break;
        }
        let marker = "start_row=";
        let at = text.rfind(marker).unwrap() + marker.len();
        let hinted: usize = text[at..]
            .split(|c: char| !c.is_ascii_digit())
            .next()
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(hinted, end, "continuation follows the last returned row");
        next_row = hinted;
    }
    assert_eq!(seen, (0..55).collect::<Vec<_>>());
}

fn extract_continuation(text: &str) -> Option<(usize, String)> {
    let cursor_marker = "cursor=\"";
    let cursor_start = text.find(cursor_marker)? + cursor_marker.len();
    let cursor = text[cursor_start..].split('"').next()?.to_string();
    let start_marker = "start_row=";
    let start_pos = text.rfind(start_marker)? + start_marker.len();
    let start_row: usize = text[start_pos..]
        .split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()?;
    Some((start_row, cursor))
}

#[test]
fn table_read_cursor_reaches_row_9000_and_last_row_of_short_row_csv() {
    // Same shape as the review report: header + 10,000 rows of eight single-digit fields.
    // Unique markers at rows 9,000 and 9,999 verify the exact logical rows are returned.
    let mut csv = String::from("a,b,c,d,e,f,g,h\n");
    for i in 0..10_000usize {
        if i == 9_000 {
            csv.push_str("9,0,0,0,9,0,0,0\n");
        } else if i == 9_999 {
            csv.push_str("9,9,9,9,9,9,9,9\n");
        } else {
            csv.push_str("1,0,1,0,1,0,1,0\n");
        }
    }
    assert!(csv.len() <= MAX_DOCUMENT_BYTES);
    let mut host = MemHost::new().with_file("short.csv", csv.as_bytes());

    // Direct jump to row 9,000 with max_rows=1: first request stops at work limit with a cursor.
    let first = tools::table_read(
        &mut host,
        &args(&[
            ("path", Value::Str("short.csv".into())),
            ("start_row", Value::Int(9_000)),
            ("max_rows", Value::Int(1)),
        ]),
    )
    .unwrap();
    assert!(
        first.contains("was not reached before the scan work limit"),
        "{first}"
    );
    let (next_start, cursor) = extract_continuation(&first)
        .unwrap_or_else(|| panic!("expected continuation cursor:\n{first}"));
    assert_eq!(next_start, 9_000);

    // Following the continuation returns row 9,000 and completes the row count.
    let second = tools::table_read(
        &mut host,
        &args(&[
            ("path", Value::Str("short.csv".into())),
            ("start_row", Value::Int(next_start as i64)),
            ("max_rows", Value::Int(1)),
            ("cursor", Value::Str(cursor.clone())),
        ]),
    )
    .unwrap();
    assert!(
        second.contains("Rows: 10000 total (showing 9000..9001)"),
        "{second}"
    );
    assert!(
        second.contains("| 9000 | 9 | 0 | 0 | 0 | 9 | 0 | 0 | 0 |"),
        "{second}"
    );
    assert!(!second.contains("work limit"), "{second}");

    // Even though the resumed scan reached EOF, row 9,000 is not the last row,
    // so the continuation preserves a cursor to reach row 9,001 directly.
    let (after_jump_start, after_jump_cursor) = extract_continuation(&second)
        .unwrap_or_else(|| panic!("expected continuation cursor for row 9001:\n{second}"));
    assert_eq!(after_jump_start, 9_001);
    let next_row = tools::table_read(
        &mut host,
        &args(&[
            ("path", Value::Str("short.csv".into())),
            ("start_row", Value::Int(after_jump_start as i64)),
            ("max_rows", Value::Int(1)),
            ("cursor", Value::Str(after_jump_cursor)),
        ]),
    )
    .unwrap();
    assert!(
        next_row.contains("Rows: 10000 total (showing 9001..9002)"),
        "{next_row}"
    );
    assert!(
        next_row.contains("| 9001 | 1 | 0 | 1 | 0 | 1 | 0 | 1 | 0 |"),
        "{next_row}"
    );
    assert!(!next_row.contains("work limit"), "{next_row}");

    // Omitting start_row defaults to the cursor's row index.
    let from_cursor = tools::table_read(
        &mut host,
        &args(&[
            ("path", Value::Str("short.csv".into())),
            ("max_rows", Value::Int(2)),
            ("cursor", Value::Str(cursor)),
        ]),
    )
    .unwrap();
    assert!(
        from_cursor.contains("Rows: 10000 total (showing "),
        "{from_cursor}"
    );
    assert!(!from_cursor.contains("work limit"), "{from_cursor}");

    // Sequential pagination with max_rows=500 walks from row 0 through row 9,999.
    let mut cur_start = Some(0usize);
    let mut cur_token: Option<String> = None;
    let mut covered_end = 0usize;
    let mut saw_last = false;
    for _ in 0..64 {
        let mut pairs = vec![
            ("path", Value::Str("short.csv".into())),
            ("max_rows", Value::Int(500)),
        ];
        if let Some(s) = cur_start {
            pairs.push(("start_row", Value::Int(s as i64)));
        }
        if let Some(t) = &cur_token {
            pairs.push(("cursor", Value::Str(t.clone())));
        }
        let page = tools::table_read(&mut host, &args(&pairs)).unwrap();
        let showing = page
            .split("(showing ")
            .nth(1)
            .and_then(|r| r.split(')').next())
            .unwrap_or_else(|| panic!("missing showing range:\n{page}"));
        let (begin, end) = showing.split_once("..").unwrap();
        let begin: usize = begin.parse().unwrap();
        let end: usize = end.parse().unwrap();
        assert_eq!(begin, covered_end, "gap or overlap in pagination");
        covered_end = end;
        if end == 10_000 {
            assert!(
                page.contains("| 9999 | 9 | 9 | 9 | 9 | 9 | 9 | 9 | 9 |"),
                "{page}"
            );
            saw_last = true;
            assert!(!page.contains("cursor="), "{page}");
            break;
        }
        let (ns, nt) = extract_continuation(&page)
            .unwrap_or_else(|| panic!("expected continuation at row {end}:\n{page}"));
        cur_start = Some(ns);
        cur_token = Some(nt);
    }
    assert!(
        saw_last,
        "did not reach row 9,999 (stopped at {covered_end})"
    );
}

#[test]
fn table_read_cursor_validation_rejects_bad_or_stale_cursors() {
    let csv = b"\xef\xbb\xbfa,b\r\n1,2\r\n3,4\r\n5,6\r\n";
    let fp = table::table_fingerprint(csv);
    let valid_row1 = table::Cursor {
        byte_offset: 13, // right after "\xef\xbb\xbfa,b\r\n1,2\r\n"
        row_index: 1,
        file_len: csv.len(),
        delimiter: b',',
        fingerprint: fp,
    };
    let rendered = table::read_with_cursor(
        "bom.csv",
        csv,
        None,
        10,
        Some(b','),
        Some(&valid_row1.encode()),
    )
    .unwrap();
    assert!(
        rendered.contains("Rows: 3 total (showing 1..3)"),
        "{rendered}"
    );
    assert!(rendered.contains("| 1 | 3 | 4 |"), "{rendered}");
    assert!(rendered.contains("| 2 | 5 | 6 |"), "{rendered}");

    // Bad syntax and version.
    for bad in [
        "not-a-cursor",
        "v2:13:1:23:2c:0000000000000000",
        "v1:+13:1:23:2c:0000000000000000",
        "v1:13:1:23:2:0000000000000000",
        "v1:13:1:23:2c:1234",
        "v1:13:1:23:22:0000000000000000", // '"'
        "v1:13:1:23:0a:0000000000000000", // '\n'
        "v1:13:1:23:ff:0000000000000000", // non-ASCII
    ] {
        let err =
            table::read_with_cursor("bom.csv", csv, None, 10, Some(b','), Some(bad)).unwrap_err();
        assert_eq!(err.code(), "invalid_argument", "{bad}: {err}");
    }

    // Wrong delimiter.
    let err = table::read_with_cursor(
        "bom.csv",
        csv,
        None,
        10,
        Some(b';'),
        Some(&valid_row1.encode()),
    )
    .unwrap_err();
    assert_eq!(err.code(), "invalid_argument");

    // start_row before cursor.row_index.
    let err = table::read_with_cursor(
        "bom.csv",
        csv,
        Some(0),
        10,
        Some(b','),
        Some(&valid_row1.encode()),
    )
    .unwrap_err();
    assert_eq!(err.code(), "invalid_argument");

    // Modified file content (same length).
    let mut modified = csv.to_vec();
    modified[13] = b'9';
    let err = table::read_with_cursor(
        "bom.csv",
        &modified,
        None,
        10,
        Some(b','),
        Some(&valid_row1.encode()),
    )
    .unwrap_err();
    assert_eq!(err.code(), "invalid_argument");

    // Modified file length.
    let mut shorter = csv.to_vec();
    shorter.pop();
    let err = table::read_with_cursor(
        "bom.csv",
        &shorter,
        None,
        10,
        Some(b','),
        Some(&valid_row1.encode()),
    )
    .unwrap_err();
    assert_eq!(err.code(), "invalid_argument");

    // Splits CRLF terminator (offset 12 is right between '\r' and '\n').
    let split_crlf = table::Cursor {
        byte_offset: 12,
        ..valid_row1
    };
    let err = table::read_with_cursor(
        "bom.csv",
        csv,
        None,
        10,
        Some(b','),
        Some(&split_crlf.encode()),
    )
    .unwrap_err();
    assert_eq!(err.code(), "invalid_argument");

    // Mid-row offset (offset 14 is right after '3').
    let mid_row = table::Cursor {
        byte_offset: 14,
        ..valid_row1
    };
    let err = table::read_with_cursor(
        "bom.csv",
        csv,
        None,
        10,
        Some(b','),
        Some(&mid_row.encode()),
    )
    .unwrap_err();
    assert_eq!(err.code(), "invalid_argument");

    // Before header end.
    let before_header = table::Cursor {
        byte_offset: 4,
        row_index: 0,
        ..valid_row1
    };
    let err = table::read_with_cursor(
        "bom.csv",
        csv,
        None,
        10,
        Some(b','),
        Some(&before_header.encode()),
    )
    .unwrap_err();
    assert_eq!(err.code(), "invalid_argument");

    // Ragged row warning qualifies that it covers scanned rows from the resume point.
    let ragged_csv = b"a,b\n1,2\n3\n4,5\n";
    let ragged_cursor = table::Cursor {
        byte_offset: 8, // start of "3\n"
        row_index: 1,
        file_len: ragged_csv.len(),
        delimiter: b',',
        fingerprint: table::table_fingerprint(ragged_csv),
    };
    let ragged_out = table::read_with_cursor(
        "ragged.csv",
        ragged_csv,
        None,
        10,
        Some(b','),
        Some(&ragged_cursor.encode()),
    )
    .unwrap();
    assert!(
        ragged_out.contains("in scanned rows from row 1"),
        "{ragged_out}"
    );
}

#[test]
fn table_read_cursor_resume_retains_full_scan_budget_for_long_row() {
    let mut csv = String::from("a,b\n");
    for _ in 0..20 {
        csv.push_str("1,2\n");
    }
    csv.push_str(&"x".repeat(370_000));
    csv.push_str(",2\n");
    assert!(csv.len() <= MAX_DOCUMENT_BYTES);
    let mut host = MemHost::new().with_file("long_row.csv", csv.as_bytes());

    let first = tools::table_read(
        &mut host,
        &args(&[("path", Value::Str("long_row.csv".into()))]),
    )
    .unwrap();
    assert!(
        first.contains("Rows: 20+ (row count stopped at work limit) total (showing 0..20)"),
        "{first}"
    );
    let (next_start, cursor) = extract_continuation(&first)
        .unwrap_or_else(|| panic!("expected continuation cursor for row 20:\n{first}"));
    assert_eq!(next_start, 20);

    let resumed = tools::table_read(
        &mut host,
        &args(&[
            ("path", Value::Str("long_row.csv".into())),
            ("start_row", Value::Int(next_start as i64)),
            ("cursor", Value::Str(cursor)),
        ]),
    )
    .unwrap();
    assert!(
        resumed.contains("Rows: 21 total (showing 20..21)"),
        "{resumed}"
    );
    assert!(resumed.contains("... (370000 bytes) | 2 |"), "{resumed}");
    assert!(!resumed.contains("too large to scan"), "{resumed}");
    assert!(!resumed.contains("cursor="), "{resumed}");
}

#[test]
fn table_read_does_not_emit_looping_cursor_for_single_oversized_record() {
    let csv = format!("a\n{}\nb\n", ",".repeat(100_000));
    let rendered = table::read(
        "wide.csv",
        csv.as_bytes(),
        table::TableOptions {
            start_row: 0,
            max_rows: 5,
            delimiter: b',',
        },
    )
    .unwrap();
    assert!(!rendered.contains("cursor="), "{rendered}");
    assert!(
        rendered.contains("too large to scan within the work limit"),
        "{rendered}"
    );
}

fn extract_delimiter_hint(text: &str) -> Option<String> {
    let marker = "delimiter=\"";
    let start = text.find(marker)? + marker.len();
    Some(text[start..].split('"').next()?.to_string())
}

#[test]
fn table_read_custom_delimiter_continuation_round_trips_and_rejects_conflict() {
    // 1. Semicolon-delimited .csv hitting the scan work limit (emits cursor + delimiter=";").
    let mut csv = String::from("a;b;c;d;e;f;g;h\n");
    for i in 0..10_000usize {
        if i == 9_000 {
            csv.push_str("9;0;0;0;9;0;0;0\n");
        } else if i == 9_999 {
            csv.push_str("9;9;9;9;9;9;9;9\n");
        } else {
            csv.push_str("1;0;1;0;1;0;1;0\n");
        }
    }
    assert!(csv.len() <= MAX_DOCUMENT_BYTES);
    let mut host = MemHost::new()
        .with_file("semi.csv", csv.as_bytes())
        .with_file("small.csv", b"k;v\n1;a\n2;b\n3;c\n")
        .with_file("tabbed.csv", csv.replace(';', "\t").as_bytes())
        .with_file("comma.tsv", csv.replace(';', ",").as_bytes());

    // Non-cursor continuation hint includes delimiter=";".
    let small_first = tools::table_read(
        &mut host,
        &args(&[
            ("path", Value::Str("small.csv".into())),
            ("max_rows", Value::Int(1)),
            ("delimiter", Value::Str(";".into())),
        ]),
    )
    .unwrap();
    assert!(
        small_first.contains("[more rows follow: pass start_row=1 delimiter=\";\" to continue]"),
        "{small_first}"
    );

    // Work-limit stop without reaching start_row emits delimiter=";" and cursor.
    let first = tools::table_read(
        &mut host,
        &args(&[
            ("path", Value::Str("semi.csv".into())),
            ("start_row", Value::Int(9_000)),
            ("max_rows", Value::Int(1)),
            ("delimiter", Value::Str(";".into())),
        ]),
    )
    .unwrap();
    assert!(
        first.contains("was not reached before the scan work limit"),
        "{first}"
    );
    let hinted_delim = extract_delimiter_hint(&first)
        .unwrap_or_else(|| panic!("expected delimiter hint:\n{first}"));
    assert_eq!(hinted_delim, ";");
    let (next_start, cursor) = extract_continuation(&first)
        .unwrap_or_else(|| panic!("expected continuation cursor:\n{first}"));
    assert_eq!(next_start, 9_000);

    // Following the advertised continuation WITH repeating delimiter succeeds and preserves delimiter=";" on the next nonfinal page.
    let with_delim = tools::table_read(
        &mut host,
        &args(&[
            ("path", Value::Str("semi.csv".into())),
            ("start_row", Value::Int(next_start as i64)),
            ("max_rows", Value::Int(1)),
            ("delimiter", Value::Str(hinted_delim)),
            ("cursor", Value::Str(cursor.clone())),
        ]),
    )
    .unwrap();
    assert!(with_delim.contains("Delimiter: ';'"), "{with_delim}");
    assert!(
        with_delim.contains("Rows: 10000 total (showing 9000..9001)"),
        "{with_delim}"
    );
    assert!(
        with_delim.contains("| 9000 | 9 | 0 | 0 | 0 | 9 | 0 | 0 | 0 |"),
        "{with_delim}"
    );
    assert_eq!(extract_delimiter_hint(&with_delim).as_deref(), Some(";"));

    // Following the continuation WITHOUT repeating delimiter uses the cursor's validated delimiter.
    let without_delim = tools::table_read(
        &mut host,
        &args(&[
            ("path", Value::Str("semi.csv".into())),
            ("start_row", Value::Int(next_start as i64)),
            ("max_rows", Value::Int(1)),
            ("cursor", Value::Str(cursor.clone())),
        ]),
    )
    .unwrap();
    assert_eq!(without_delim, with_delim);

    // Also follow the second page's cursor without repeating delimiter.
    let (row_9001, cursor_9001) = extract_continuation(&without_delim)
        .unwrap_or_else(|| panic!("expected cursor for row 9001:\n{without_delim}"));
    assert_eq!(row_9001, 9_001);
    let next_page = tools::table_read(
        &mut host,
        &args(&[
            ("path", Value::Str("semi.csv".into())),
            ("start_row", Value::Int(row_9001 as i64)),
            ("max_rows", Value::Int(1)),
            ("cursor", Value::Str(cursor_9001)),
        ]),
    )
    .unwrap();
    assert!(next_page.contains("Delimiter: ';'"), "{next_page}");
    assert!(
        next_page.contains("Rows: 10000 total (showing 9001..9002)"),
        "{next_page}"
    );

    // Explicitly passing a conflicting delimiter is still rejected.
    for conflict in [",", "tab", "|"] {
        let err = tools::table_read(
            &mut host,
            &args(&[
                ("path", Value::Str("semi.csv".into())),
                ("start_row", Value::Int(next_start as i64)),
                ("max_rows", Value::Int(1)),
                ("delimiter", Value::Str(conflict.into())),
                ("cursor", Value::Str(cursor.clone())),
            ]),
        )
        .unwrap_err();
        assert_eq!(err.code(), "invalid_argument", "{conflict}: {err}");
    }

    // 2. Tab delimiter on a .csv file emits delimiter="tab" and resumes with or without it.
    let tab_first = tools::table_read(
        &mut host,
        &args(&[
            ("path", Value::Str("tabbed.csv".into())),
            ("start_row", Value::Int(9_000)),
            ("max_rows", Value::Int(1)),
            ("delimiter", Value::Str("tab".into())),
        ]),
    )
    .unwrap();
    assert_eq!(extract_delimiter_hint(&tab_first).as_deref(), Some("tab"));
    let (tab_start, tab_cursor) = extract_continuation(&tab_first).unwrap();
    let tab_resumed = tools::table_read(
        &mut host,
        &args(&[
            ("path", Value::Str("tabbed.csv".into())),
            ("start_row", Value::Int(tab_start as i64)),
            ("max_rows", Value::Int(1)),
            ("cursor", Value::Str(tab_cursor)),
        ]),
    )
    .unwrap();
    assert!(
        tab_resumed.contains("Delimiter: tab (\\t)"),
        "{tab_resumed}"
    );
    assert!(
        tab_resumed.contains("| 9000 | 9 | 0 | 0 | 0 | 9 | 0 | 0 | 0 |"),
        "{tab_resumed}"
    );

    // 3. Comma delimiter on a .tsv file emits delimiter="," and resumes with or without it.
    let tsv_first = tools::table_read(
        &mut host,
        &args(&[
            ("path", Value::Str("comma.tsv".into())),
            ("start_row", Value::Int(9_000)),
            ("max_rows", Value::Int(1)),
            ("delimiter", Value::Str(",".into())),
        ]),
    )
    .unwrap();
    assert_eq!(extract_delimiter_hint(&tsv_first).as_deref(), Some(","));
    let (tsv_start, tsv_cursor) = extract_continuation(&tsv_first).unwrap();
    let tsv_resumed = tools::table_read(
        &mut host,
        &args(&[
            ("path", Value::Str("comma.tsv".into())),
            ("start_row", Value::Int(tsv_start as i64)),
            ("max_rows", Value::Int(1)),
            ("cursor", Value::Str(tsv_cursor)),
        ]),
    )
    .unwrap();
    assert!(
        tsv_resumed.contains("Delimiter: comma (,)"),
        "{tsv_resumed}"
    );
    assert!(
        tsv_resumed.contains("| 9000 | 9 | 0 | 0 | 0 | 9 | 0 | 0 | 0 |"),
        "{tsv_resumed}"
    );

    // 4. Truncated page that also renders rows (with rows > 0) emits delimiter=";".
    let payload = "x".repeat(8_990);
    let mut wide_semi = String::from("blob;idx\n");
    for i in 0..55 {
        wide_semi.push_str(&format!("row{i:02}_{payload};{i}\n"));
    }
    assert!(wide_semi.len() <= MAX_DOCUMENT_BYTES);
    let mut host = host.with_file("wide_semi.csv", wide_semi.as_bytes());
    let wide_first = tools::table_read(
        &mut host,
        &args(&[
            ("path", Value::Str("wide_semi.csv".into())),
            ("delimiter", Value::Str(";".into())),
        ]),
    )
    .unwrap();
    assert!(
        wide_first.contains("+ (row count stopped at work limit)"),
        "{wide_first}"
    );
    assert_eq!(extract_delimiter_hint(&wide_first).as_deref(), Some(";"));
    let (wide_start, wide_cursor) = extract_continuation(&wide_first).unwrap();
    let wide_next = tools::table_read(
        &mut host,
        &args(&[
            ("path", Value::Str("wide_semi.csv".into())),
            ("start_row", Value::Int(wide_start as i64)),
            ("cursor", Value::Str(wide_cursor)),
        ]),
    )
    .unwrap();
    assert!(
        wide_next.contains(&format!("Rows: 55 total (showing {wide_start}..55)")),
        "{wide_next}"
    );
    assert!(wide_next.contains("Delimiter: ';'"), "{wide_next}");

    // 5. Edge truncation where last_idx == total_rows also emits delimiter=";".
    let mut edge_csv = String::from("a;b\n");
    for i in 0..200 {
        edge_csv.push_str(&format!("{i};val_{i}\n"));
    }
    let parsed_edge = table::parse_with_budget(
        "edge.csv",
        edge_csv.as_bytes(),
        table::TableOptions {
            start_row: 0,
            max_rows: 500,
            delimiter: b';',
        },
        40_000,
    )
    .unwrap();
    assert!(parsed_edge.scan_truncated);
    let rendered_edge = table::render_table("edge.csv", &parsed_edge, 0, parsed_edge.delimiter);
    assert!(
        rendered_edge.contains(&format!(
            "[scan stopped at work limit after {} rows; pass start_row={} delimiter=\";\" cursor=\"v1:",
            parsed_edge.total_rows, parsed_edge.total_rows
        )),
        "{rendered_edge}"
    );
}

#[test]
fn viewers_align_document_size_limits_with_512kib_gateway_cap() {
    assert_eq!(MAX_DOCUMENT_BYTES, 512 * 1024);
    assert_eq!(table::MAX_TABLE_BYTES, MAX_DOCUMENT_BYTES);
    assert_eq!(notebook::MAX_NOTEBOOK_BYTES, MAX_DOCUMENT_BYTES);
    assert_eq!(pdf::MAX_PDF_BYTES, MAX_DOCUMENT_BYTES);

    let oversize = vec![b'x'; MAX_DOCUMENT_BYTES + 1];
    let tbl_err = table::parse(
        "huge.csv",
        &oversize,
        table::TableOptions {
            start_row: 0,
            max_rows: 5,
            delimiter: b',',
        },
    )
    .unwrap_err();
    assert_eq!(tbl_err.code(), "too_large");
    assert!(tbl_err.to_string().contains("524288"));

    let nb_err = notebook::outline("huge.ipynb", &oversize).unwrap_err();
    assert_eq!(nb_err.code(), "too_large");

    let pdf_err = pdf::inspect(
        "huge.pdf",
        &oversize,
        pdf::PdfOptions {
            start_page: 1,
            max_pages: 1,
        },
    )
    .unwrap_err();
    assert_eq!(pdf_err.code(), "too_large");
}

// ---------------------------------------------------------------------------
// Synthetic PDF builder & tests
// ---------------------------------------------------------------------------

struct PdfBuilder {
    version: &'static str,
    objects: Vec<(u32, Vec<u8>)>,
    root: u32,
    info: Option<u32>,
    encrypt: Option<u32>,
}

impl PdfBuilder {
    fn new(version: &'static str) -> Self {
        Self {
            version,
            objects: Vec::new(),
            root: 1,
            info: None,
            encrypt: None,
        }
    }

    fn obj(&mut self, id: u32, body: impl Into<Vec<u8>>) {
        self.objects.push((id, body.into()));
    }

    fn stream_obj(&mut self, id: u32, extra_dict: &str, data: &[u8]) {
        let mut body = Vec::new();
        if extra_dict.is_empty() {
            body.extend_from_slice(format!("<< /Length {} >>\nstream\n", data.len()).as_bytes());
        } else {
            body.extend_from_slice(
                format!("<< {extra_dict} /Length {} >>\nstream\n", data.len()).as_bytes(),
            );
        }
        body.extend_from_slice(data);
        body.extend_from_slice(b"\nendstream");
        self.objects.push((id, body));
    }

    fn build(self) -> Vec<u8> {
        let mut out = format!("%PDF-{}\n%\u{00e2}\u{00e3}\n", self.version).into_bytes();
        let mut offsets = Vec::new();
        let max_id = self.objects.iter().map(|(id, _)| *id).max().unwrap_or(0);
        for (id, body) in &self.objects {
            offsets.push((*id, out.len()));
            out.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref_pos = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", max_id + 1).as_bytes());
        for id in 1..=max_id {
            let off = offsets
                .iter()
                .find(|(oid, _)| *oid == id)
                .map_or(0, |(_, off)| *off);
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        let mut trailer = format!("trailer\n<< /Size {} /Root {} 0 R", max_id + 1, self.root);
        if let Some(info) = self.info {
            trailer.push_str(&format!(" /Info {info} 0 R"));
        }
        if let Some(enc) = self.encrypt {
            trailer.push_str(&format!(" /Encrypt {enc} 0 R"));
        }
        trailer.push_str(&format!(" >>\nstartxref\n{xref_pos}\n%%EOF\n"));
        out.extend_from_slice(trailer.as_bytes());
        out
    }
}

fn sample_multipage_pdf() -> Vec<u8> {
    let mut b = PdfBuilder::new("1.7");
    b.root = 1;
    b.info = Some(7);
    b.obj(1, b"<< /Type /Catalog /Pages 2 0 R >>");
    b.obj(2, b"<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 >>");
    b.obj(
        3,
        b"<< /Type /Page /Parent 2 0 R /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> /Contents 4 0 R >>",
    );
    b.stream_obj(
        4,
        "",
        b"BT /F1 12 Tf 72 720 Td (Hello \\(PDF\\)) Tj 0 -18 Td [(Agent) -250 (206)] TJ ET",
    );
    b.obj(
        5,
        b"<< /Type /Page /Parent 2 0 R /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> /Contents 6 0 R >>",
    );
    let page2_raw = b"BT /F1 12 Tf (Flate compressed page two) Tj ET";
    let page2_zlib = miniz_oxide::deflate::compress_to_vec_zlib(page2_raw, 6);
    b.stream_obj(6, "/Filter /FlateDecode", &page2_zlib);
    // UTF-16BE title: "Report" -> FE FF 00 52 00 65 00 70 00 6F 00 72 00 74
    b.obj(
        7,
        b"<< /Title <FEFF005200650070006F00720074> /Author (Ada Lovelace) /Producer (A206 Test) >>",
    );
    b.build()
}

#[test]
fn pdf_read_extracts_metadata_uncompressed_and_flate_pages() {
    let pdf_bytes = sample_multipage_pdf();
    let inspection = pdf::inspect(
        "report.pdf",
        &pdf_bytes,
        pdf::PdfOptions {
            start_page: 1,
            max_pages: 10,
        },
    )
    .unwrap();

    assert_eq!(inspection.version, "1.7");
    assert_eq!(inspection.page_count, 2);
    assert!(!inspection.encrypted);
    assert_eq!(inspection.extractable_text_pages, 2);
    assert_eq!(inspection.metadata.title.as_deref(), Some("Report"));
    assert_eq!(inspection.metadata.author.as_deref(), Some("Ada Lovelace"));
    assert_eq!(inspection.metadata.producer.as_deref(), Some("A206 Test"));
    assert_eq!(inspection.pages[0].text, "Hello (PDF)\nAgent 206");
    assert_eq!(inspection.pages[1].text, "Flate compressed page two");

    // Check pagination through tool entry point.
    let mut host = MemHost::new().with_file("report.pdf", pdf_bytes);
    let page2 = tools::pdf_read(
        &mut host,
        &args(&[
            ("path", Value::Str("report.pdf".into())),
            ("start_page", Value::Int(2)),
            ("max_pages", Value::Int(1)),
        ]),
    )
    .unwrap();
    assert!(page2.contains("pdf_version: 1.7"));
    assert!(page2.contains("page_count: 2"));
    assert!(page2.contains("encrypted: false"));
    assert!(page2.contains("extractable_text_pages: 1"));
    assert!(page2.contains("title: Report"));
    assert!(page2.contains("--- Page 2 ---"));
    assert!(page2.contains("Flate compressed page two"));
    assert!(!page2.contains("Hello (PDF)"));
}

#[test]
fn pdf_read_supports_tounicode_cmap_mappings() {
    let mut b = PdfBuilder::new("1.5");
    b.obj(1, b"<< /Type /Catalog /Pages 2 0 R >>");
    b.obj(2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.obj(
        3,
        b"<< /Type /Page /Parent 2 0 R /Resources << /Font << /F1 4 0 R >> >> /Contents 6 0 R >>",
    );
    b.obj(
        4,
        b"<< /Type /Font /Subtype /Type0 /Encoding /Identity-H /ToUnicode 5 0 R >>",
    );
    let cmap = b"beginbfchar\n<0001> <0048>\n<0002> <0069>\nendbfchar\nbeginbfrange\n<0003> <0004> <0021>\nendbfrange\n";
    b.stream_obj(5, "", cmap);
    b.stream_obj(6, "", b"BT /F1 12 Tf <000100020003> Tj ET");

    let inspection = pdf::inspect(
        "cmap.pdf",
        &b.build(),
        pdf::PdfOptions {
            start_page: 1,
            max_pages: 5,
        },
    )
    .unwrap();
    assert_eq!(inspection.extractable_text_pages, 1);
    assert_eq!(inspection.pages[0].text, "Hi!");
}

#[test]
fn pdf_read_reports_encrypted_honestly_without_fabricating_text() {
    let mut b = PdfBuilder::new("1.6");
    b.encrypt = Some(5);
    b.obj(1, b"<< /Type /Catalog /Pages 2 0 R >>");
    b.obj(2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.obj(3, b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>");
    b.stream_obj(4, "", b"BT (encrypted ciphertext) Tj ET");
    b.obj(5, b"<< /Filter /Standard /V 4 /R 4 >>");

    let rendered = pdf::read(
        "secret.pdf",
        &b.build(),
        pdf::PdfOptions {
            start_page: 1,
            max_pages: 5,
        },
    )
    .unwrap();
    assert!(rendered.contains("encrypted: true"));
    assert!(rendered.contains("extractable_text_pages: 0"));
    assert!(rendered.contains("notes:"));
    assert!(rendered.contains("encrypted"));
    assert!(!rendered.contains("encrypted ciphertext"));
}

#[test]
fn pdf_read_reports_scanned_image_only_and_unsupported_filters_honestly() {
    // Page 1: image XObject only (scanned). Page 2: unsupported /LZWDecode stream.
    // Page 3: unmapped CID /Identity-H font with no /ToUnicode.
    let mut b = PdfBuilder::new("1.4");
    b.obj(1, b"<< /Type /Catalog /Pages 2 0 R >>");
    b.obj(2, b"<< /Type /Pages /Kids [3 0 R 6 0 R 8 0 R] /Count 3 >>");
    // Page 1 (scanned image)
    b.obj(
        3,
        b"<< /Type /Page /Parent 2 0 R /Resources << /XObject << /Im0 4 0 R >> >> /Contents 5 0 R >>",
    );
    b.stream_obj(4, "/Type /XObject /Subtype /Image /Width 1 /Height 1", &[0]);
    b.stream_obj(5, "", b"q 100 0 0 100 0 0 cm /Im0 Do Q");
    // Page 2 (unsupported LZWDecode)
    b.obj(6, b"<< /Type /Page /Parent 2 0 R /Contents 7 0 R >>");
    b.stream_obj(7, "/Filter /LZWDecode", &[0x80, 0x0b, 0x60]);
    // Page 3 (CID without ToUnicode)
    b.obj(
        8,
        b"<< /Type /Page /Parent 2 0 R /Resources << /Font << /F0 9 0 R >> >> /Contents 10 0 R >>",
    );
    b.obj(
        9,
        b"<< /Type /Font /Subtype /Type0 /Encoding /Identity-H >>",
    );
    b.stream_obj(10, "", b"BT /F0 12 Tf <00410042> Tj ET");

    let inspection = pdf::inspect(
        "tricky.pdf",
        &b.build(),
        pdf::PdfOptions {
            start_page: 1,
            max_pages: 5,
        },
    )
    .unwrap();
    assert!(!inspection.encrypted);
    assert_eq!(inspection.page_count, 3);
    assert_eq!(inspection.extractable_text_pages, 0);
    assert!(inspection.pages[0].has_images);
    assert!(inspection.pages[0].text.is_empty());
    assert!(inspection.pages[1].text.is_empty());
    assert!(inspection.pages[2].text.is_empty());
    assert!(
        inspection
            .notes
            .iter()
            .any(|n| n.contains("page 1") && n.contains("scanned/image-only")),
        "{:?}",
        inspection.notes
    );
    assert!(
        inspection
            .notes
            .iter()
            .any(|n| n.contains("page 2") && n.contains("/LZWDecode")),
        "{:?}",
        inspection.notes
    );
    assert!(
        inspection
            .notes
            .iter()
            .any(|n| n.contains("page 3") && n.contains("ToUnicode")),
        "{:?}",
        inspection.notes
    );
}

#[test]
fn pdf_rejects_non_pdf_bytes() {
    let err = pdf::inspect(
        "not.pdf",
        b"just plain text",
        pdf::PdfOptions {
            start_page: 1,
            max_pages: 1,
        },
    )
    .unwrap_err();
    assert_eq!(err.code(), "invalid_pdf");
}

#[test]
fn pdf_read_decodes_winansi_macroman_standard_and_differences_encodings() {
    let mut b = PdfBuilder::new("1.4");
    b.obj(1, b"<< /Type /Catalog /Pages 2 0 R >>");
    b.obj(2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.obj(
        3,
        b"<< /Type /Page /Parent 2 0 R /Resources << /Font << /FWin 4 0 R /FMac 5 0 R /FStd 6 0 R /FDiff 7 0 R >> >> /Contents 8 0 R >>",
    );
    b.obj(
        4,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
    );
    b.obj(
        5,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /MacRomanEncoding >>",
    );
    b.obj(
        6,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /StandardEncoding >>",
    );
    b.obj(
        7,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding << /Type /Encoding /BaseEncoding /WinAnsiEncoding /Differences [ 128 /Euro 129 /uni03B1 130 /fi 131 /Gbreve 132 /gbreve 133 /Scedilla 134 /scedilla 135 /Ccaron.sc 136 /f_i 137 /u1F600 ] >> >>",
    );
    // WinAnsi: 0x80='€', 0x95='•', alternate Annex D.2 bullet codes 0x7F/0x81/0x8D/0x8F/0x90/0x9D='•', 0xE9='é'
    // MacRoman: 0x8E='é', 0xA5='•', 0xDB='¤'
    // Standard: 0xAE='ﬁ', 0xD0='—'
    // Differences: 0x80='€', 0x81='α', 0x82='ﬁ', 0x83='Ğ', 0x84='ğ', 0x85='Ş', 0x86='ş', 0x87='Č', 0x88='fi', 0x89='😀'
    b.stream_obj(
        8,
        "",
        b"BT /FWin 12 Tf <80957F818D8F909DE9> Tj T* /FMac 12 Tf <8EA5DB> Tj T* /FStd 12 Tf <AED0> Tj T* /FDiff 12 Tf <80818283848586878889> Tj ET",
    );

    let inspection = pdf::inspect(
        "encodings.pdf",
        &b.build(),
        pdf::PdfOptions {
            start_page: 1,
            max_pages: 5,
        },
    )
    .unwrap();

    assert_eq!(inspection.extractable_text_pages, 1);
    assert_eq!(
        inspection.pages[0].text,
        "\u{20AC}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{00E9}\n\u{00E9}\u{2022}\u{00A4}\n\u{FB01}\u{2014}\n\u{20AC}\u{03B1}\u{FB01}\u{011E}\u{011F}\u{015E}\u{015F}\u{010C}fi\u{1F600}"
    );
    assert!(inspection.notes.is_empty(), "{:?}", inspection.notes);
}

#[test]
fn pdf_read_keeps_decodable_components_of_ligature_glyph_names() {
    let mut b = PdfBuilder::new("1.5");
    b.obj(1, b"<< /Type /Catalog /Pages 2 0 R >>");
    b.obj(2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.obj(
        3,
        b"<< /Type /Page /Parent 2 0 R /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>",
    );
    // 0x80: unknown middle component; 0x81: invalid `uni` scalar between valid ones;
    // 0x82: invalid `u` scalar before a valid component.
    b.obj(
        4,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding << /Type /Encoding /BaseEncoding /WinAnsiEncoding /Differences [ 128 /f_nosuchglyphname_i 129 /uni03B1_uniD800_uni03B2 130 /u110000_a ] >> >>",
    );
    b.stream_obj(5, "", b"BT /F1 12 Tf <80> Tj T* <81> Tj T* <82> Tj ET");
    let inspection = pdf::inspect(
        "ligature.pdf",
        &b.build(),
        pdf::PdfOptions {
            start_page: 1,
            max_pages: 1,
        },
    )
    .unwrap();
    assert_eq!(inspection.pages[0].text, "fi\n\u{03B1}\u{03B2}\na");
    // Each name above drops a component, so the page must say text was omitted
    // even though part of every mapping was recovered.
    assert!(
        inspection
            .notes
            .iter()
            .any(|note| note.contains("unmapped glyph names") && note.contains("page 1")),
        "{:?}",
        inspection.notes
    );
}

#[test]
fn pdf_read_does_not_warn_when_every_glyph_component_decodes() {
    let mut b = PdfBuilder::new("1.5");
    b.obj(1, b"<< /Type /Catalog /Pages 2 0 R >>");
    b.obj(2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.obj(
        3,
        b"<< /Type /Page /Parent 2 0 R /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>",
    );
    b.obj(
        4,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding << /Type /Encoding /BaseEncoding /WinAnsiEncoding /Differences [ 128 /f_i /uni03B1_uni03B2 /.notdef ] >> >>",
    );
    b.stream_obj(5, "", b"BT /F1 12 Tf <80> Tj T* <81> Tj T* <82> Tj ET");
    let inspection = pdf::inspect(
        "complete.pdf",
        &b.build(),
        pdf::PdfOptions {
            start_page: 1,
            max_pages: 1,
        },
    )
    .unwrap();
    assert_eq!(inspection.pages[0].text, "fi\n\u{03B1}\u{03B2}");
    assert!(inspection.notes.is_empty(), "{:?}", inspection.notes);
}

#[test]
fn pdf_read_preserves_inherited_active_font_in_form_with_own_resources() {
    let mut b = PdfBuilder::new("1.5");
    b.obj(1, b"<< /Type /Catalog /Pages 2 0 R >>");
    b.obj(2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.obj(
        3,
        b"<< /Type /Page /Parent 2 0 R /Resources << /Font << /F1 4 0 R >> /XObject << /FmEmpty 5 0 R /FmShadow 6 0 R >> >> /Contents 8 0 R >>",
    );
    // Page /F1 uses WinAnsiEncoding (0x80 -> '€').
    b.obj(
        4,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
    );
    // Form with its own empty /Resources dict showing text before any Tf.
    b.stream_obj(
        5,
        "/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Resources << >>",
        b"BT <80> Tj ET",
    );
    // Form with its own /Resources redefining /F1 as MacRomanEncoding (0x80 -> 'Ä'):
    // 1. Shows <80> before Tf -> inherited page WinAnsi ('€')
    // 2. Saves state (q), selects form's /F1, shows <80> -> MacRoman ('Ä'), restores state (Q)
    // 3. Shows <80> -> restored inherited WinAnsi ('€')
    // 4. Selects form's /F1 without q/Q, shows <80> -> MacRoman ('Ä')
    b.stream_obj(
        6,
        "/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Resources << /Font << /F1 7 0 R >> >>",
        b"BT <80> Tj ET q BT /F1 12 Tf <80> Tj ET Q BT <80> Tj ET BT /F1 12 Tf <80> Tj ET",
    );
    b.obj(
        7,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /MacRomanEncoding >>",
    );
    // Page selects /F1, invokes both forms, then prints <80> again (must still use page /F1 '€').
    b.stream_obj(
        8,
        "",
        b"BT /F1 12 Tf (Page) Tj ET /FmEmpty Do /FmShadow Do BT <80> Tj ET",
    );

    let inspection = pdf::inspect(
        "form_inherited_font.pdf",
        &b.build(),
        pdf::PdfOptions {
            start_page: 1,
            max_pages: 5,
        },
    )
    .unwrap();

    assert_eq!(inspection.extractable_text_pages, 1);
    assert_eq!(
        inspection.pages[0].text,
        "Page\n\u{20AC}\n\u{20AC}\n\u{00C4}\n\u{20AC}\n\u{00C4}\n\u{20AC}"
    );
    assert!(inspection.notes.is_empty(), "{:?}", inspection.notes);
}

#[test]
fn pdf_read_rejects_pdfdoc_and_symbolic_descriptor_as_font_encoding() {
    let mut b = PdfBuilder::new("1.4");
    b.obj(1, b"<< /Type /Catalog /Pages 2 0 R >>");
    b.obj(2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.obj(
        3,
        b"<< /Type /Page /Parent 2 0 R /Resources << /Font << /FDoc 4 0 R /FSym 5 0 R >> >> /Contents 7 0 R >>",
    );
    b.obj(
        4,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /PDFDocEncoding >>",
    );
    b.obj(
        5,
        b"<< /Type /Font /Subtype /TrueType /BaseFont /CustomIcons /FontDescriptor 6 0 R >>",
    );
    // Flags = 4 (Symbolic bit set, Nonsymbolic bit 32 clear).
    b.obj(
        6,
        b"<< /Type /FontDescriptor /FontName /CustomIcons /Flags 4 >>",
    );
    b.stream_obj(7, "", b"BT /FDoc 12 Tf <80> Tj /FSym 12 Tf <41> Tj ET");

    let inspection = pdf::inspect(
        "non_font_encodings.pdf",
        &b.build(),
        pdf::PdfOptions {
            start_page: 1,
            max_pages: 5,
        },
    )
    .unwrap();

    assert_eq!(inspection.extractable_text_pages, 0);
    assert!(inspection.pages[0].text.is_empty());
    assert!(
        inspection
            .notes
            .iter()
            .any(|n| n.contains("PDFDocEncoding") && n.contains("unsupported font encoding")),
        "{:?}",
        inspection.notes
    );
    assert!(
        inspection
            .notes
            .iter()
            .any(|n| n.contains("CustomIcons") && n.contains("unsupported font encoding")),
        "{:?}",
        inspection.notes
    );
}

#[test]
fn pdf_read_reports_unsupported_simple_font_encoding_honestly() {
    let mut b = PdfBuilder::new("1.4");
    b.obj(1, b"<< /Type /Catalog /Pages 2 0 R >>");
    b.obj(2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.obj(
        3,
        b"<< /Type /Page /Parent 2 0 R /Resources << /Font << /FBad 4 0 R >> >> /Contents 5 0 R >>",
    );
    b.obj(
        4,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /MacExpertEncoding >>",
    );
    b.stream_obj(5, "", b"BT /FBad 12 Tf <804142> Tj ET");

    let inspection = pdf::inspect(
        "unsupported_enc.pdf",
        &b.build(),
        pdf::PdfOptions {
            start_page: 1,
            max_pages: 5,
        },
    )
    .unwrap();

    assert_eq!(inspection.extractable_text_pages, 0);
    assert!(inspection.pages[0].text.is_empty());
    assert!(
        inspection
            .notes
            .iter()
            .any(|n| n.contains("MacExpertEncoding") && n.contains("unsupported font encoding")),
        "{:?}",
        inspection.notes
    );
}

#[test]
fn pdf_read_extracts_text_from_embedded_form_xobjects() {
    let mut b = PdfBuilder::new("1.5");
    b.obj(1, b"<< /Type /Catalog /Pages 2 0 R >>");
    b.obj(2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.obj(
        3,
        b"<< /Type /Page /Parent 2 0 R /Resources << /XObject << /FmLeft 4 0 R /FmRight 5 0 R >> >> /Contents 8 0 R >>",
    );
    // Left embedded page with its own WinAnsi font (0x80 -> Euro).
    b.stream_obj(
        4,
        "/Type /XObject /Subtype /Form /BBox [0 0 300 400] /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >> >> >>",
        b"BT /F1 12 Tf (Price: ) Tj <80> Tj (10) Tj ET",
    );
    // Right embedded page containing a nested Form XObject (/FmInner).
    b.stream_obj(
        5,
        "/Type /XObject /Subtype /Form /BBox [0 0 300 400] /Resources << /Font << /F2 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >> >> /XObject << /FmInner 6 0 R >> >>",
        b"BT /F2 12 Tf (Right page) Tj ET /FmInner Do",
    );
    // Nested Form XObject inheriting parent resources (no own /Resources).
    b.stream_obj(
        6,
        "/Type /XObject /Subtype /Form /BBox [0 0 100 100]",
        b"BT /F2 10 Tf (Nested note) Tj ET",
    );
    // Outer page only places and draws the two Form XObjects (and reuses /FmLeft).
    b.stream_obj(
        8,
        "",
        b"q 1 0 0 1 0 0 cm /FmLeft Do Q q 1 0 0 1 300 0 cm /FmRight Do Q",
    );

    let inspection = pdf::inspect(
        "forms.pdf",
        &b.build(),
        pdf::PdfOptions {
            start_page: 1,
            max_pages: 5,
        },
    )
    .unwrap();

    assert_eq!(inspection.extractable_text_pages, 1);
    assert_eq!(
        inspection.pages[0].text,
        "Price: \u{20AC}10\nRight page\nNested note"
    );
    assert!(inspection.notes.is_empty(), "{:?}", inspection.notes);
}

#[test]
fn pdf_read_handles_cyclic_form_xobjects_honestly() {
    let mut b = PdfBuilder::new("1.5");
    b.obj(1, b"<< /Type /Catalog /Pages 2 0 R >>");
    b.obj(2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.obj(
        3,
        b"<< /Type /Page /Parent 2 0 R /Resources << /XObject << /FmA 4 0 R >> >> /Contents 6 0 R >>",
    );
    b.stream_obj(
        4,
        "/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Resources << /XObject << /FmB 5 0 R >> >>",
        b"/FmB Do",
    );
    b.stream_obj(
        5,
        "/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Resources << /XObject << /FmA 4 0 R >> >>",
        b"/FmA Do",
    );
    b.stream_obj(6, "", b"/FmA Do");

    let inspection = pdf::inspect(
        "cycle.pdf",
        &b.build(),
        pdf::PdfOptions {
            start_page: 1,
            max_pages: 5,
        },
    )
    .unwrap();

    assert!(
        inspection
            .notes
            .iter()
            .any(|n| n.contains("skipped recursive Form XObject")),
        "{:?}",
        inspection.notes
    );
    assert!(
        !inspection
            .notes
            .iter()
            .any(|n| n.contains("contains no extractable text")),
        "skipped forms should not be misreported as empty page: {:?}",
        inspection.notes
    );
}

#[test]
fn pdf_read_restores_font_on_graphics_state_save_restore() {
    let mut b = PdfBuilder::new("1.5");
    b.obj(1, b"<< /Type /Catalog /Pages 2 0 R >>");
    b.obj(2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.obj(
        3,
        b"<< /Type /Page /Parent 2 0 R /Resources << /Font << /FA 4 0 R /FB 6 0 R >> >> /Contents 8 0 R >>",
    );
    // Font A maps 0x01 -> 'A'
    b.obj(
        4,
        b"<< /Type /Font /Subtype /Type0 /Encoding /Identity-H /ToUnicode 5 0 R >>",
    );
    b.stream_obj(5, "", b"beginbfchar\n<0001> <0041>\nendbfchar\n");
    // Font B maps 0x01 -> 'B'
    b.obj(
        6,
        b"<< /Type /Font /Subtype /Type0 /Encoding /Identity-H /ToUnicode 7 0 R >>",
    );
    b.stream_obj(7, "", b"beginbfchar\n<0001> <0042>\nendbfchar\n");
    // Select FA, save state (q), select FB in a second text object, restore state (Q),
    // and show <0001> again without a new Tf -> must decode using restored FA ('A')!
    b.stream_obj(
        8,
        "",
        b"BT /FA 12 Tf <0001> Tj ET q BT /FB 12 Tf <0001> Tj ET Q BT <0001> Tj ET",
    );

    let inspection = pdf::inspect(
        "gstate_font.pdf",
        &b.build(),
        pdf::PdfOptions {
            start_page: 1,
            max_pages: 5,
        },
    )
    .unwrap();

    assert_eq!(inspection.extractable_text_pages, 1);
    assert_eq!(inspection.pages[0].text, "A\nB\nA");
}

// ---------------------------------------------------------------------------
// Panel tests
// ---------------------------------------------------------------------------

#[test]
fn panel_overview_scans_documents_and_validates() {
    let mut host = MemHost::new()
        .with_found(
            NOTEBOOK_GLOB,
            vec![
                FoundEntry {
                    path: "notebooks/Explore.IPYNB".into(),
                    kind: EntryKind::File,
                },
                FoundEntry {
                    path: "fake.ipynb".into(),
                    kind: EntryKind::Directory,
                },
            ],
            false,
        )
        .with_found(
            CSV_GLOB,
            vec![FoundEntry {
                path: "data/Sales.CSV".into(),
                kind: EntryKind::File,
            }],
            true,
        )
        .with_found(
            PDF_GLOB,
            vec![FoundEntry {
                path: "docs/Spec.PDF".into(),
                kind: EntryKind::File,
            }],
            false,
        );

    let view = panel::overview(&mut host, None).unwrap();
    view.validate().unwrap();

    assert_eq!(host.find_calls.len(), 4);
    assert_eq!(host.find_calls[0].1, "*.[iI][pP][yY][nN][bB]");
    assert_eq!(host.find_calls[1].1, "*.[cC][sS][vV]");
    assert_eq!(host.find_calls[2].1, "*.[tT][sS][vV]");
    assert_eq!(host.find_calls[3].1, "*.[pP][dD][fF]");
    assert!(view.nodes.iter().any(|n| matches!(
        n,
        Node::Heading { text } if text == "Workspace documents"
    )));
    assert!(view.nodes.iter().any(|n| matches!(
        n,
        Node::Button { id, label } if id == REFRESH_BUTTON && label == "Refresh"
    )));
    assert!(view.nodes.iter().any(|n| matches!(
        n,
        Node::Badge { tone: Tone::Warning, text } if text.contains("3+ documents")
    )));
    assert!(view.nodes.iter().any(|n| matches!(
        n,
        Node::Section { title: Some(t), nodes }
            if t == "Notebooks (.ipynb)"
            && nodes.contains(&Node::List { items: vec!["notebooks/Explore.IPYNB".into()] })
    )));
    // Directory entry ending in .ipynb must be filtered out.
    let serialized = format!("{view:?}");
    assert!(!serialized.contains("fake.ipynb"));
}

#[test]
fn panel_overview_handles_empty_workspace_refresh_and_denial() {
    let mut empty = MemHost::new();
    let view = panel::overview(&mut empty, None).unwrap();
    view.validate().unwrap();
    assert!(view.nodes.iter().any(|n| matches!(
        n,
        Node::Badge { tone: Tone::Neutral, text } if text.contains("No supported documents")
    )));

    let mut populated = MemHost::new().with_found(
        TSV_GLOB,
        vec![FoundEntry {
            path: "a.TSV".into(),
            kind: EntryKind::File,
        }],
        false,
    );
    let refreshed = panel::overview(
        &mut populated,
        Some(&UiEvent {
            element: REFRESH_BUTTON.into(),
        }),
    )
    .unwrap();
    refreshed.validate().unwrap();
    assert!(refreshed.nodes.iter().any(|n| matches!(
        n,
        Node::Badge { tone: Tone::Success, text } if text.contains("Refreshed: 1")
    )));

    let mut denied = MemHost::new();
    denied.deny = true;
    let err: GuestError = panel::overview(&mut denied, None).unwrap_err().into();
    assert_eq!(err.code, "denied");
}
