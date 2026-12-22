#![forbid(unsafe_code)]

use crate::{
    host::Host,
    notebook,
    panel::{self, REFRESH_BUTTON},
    pdf, table, tools,
};
use a206_extension_sdk::{
    Args, EntryKind, FindResult, FoundEntry, GuestError, HostErrorCode, HostFailure, Node, Tone,
    UiEvent, Value,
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

// ---------------------------------------------------------------------------
// Panel tests
// ---------------------------------------------------------------------------

#[test]
fn panel_overview_scans_documents_and_validates() {
    let mut host = MemHost::new()
        .with_found(
            "*.ipynb",
            vec![
                FoundEntry {
                    path: "notebooks/explore.ipynb".into(),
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
            "*.csv",
            vec![FoundEntry {
                path: "data/sales.csv".into(),
                kind: EntryKind::File,
            }],
            true,
        )
        .with_found(
            "*.pdf",
            vec![FoundEntry {
                path: "docs/spec.pdf".into(),
                kind: EntryKind::File,
            }],
            false,
        );

    let view = panel::overview(&mut host, None).unwrap();
    view.validate().unwrap();

    assert_eq!(host.find_calls.len(), 4);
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
            && nodes.contains(&Node::List { items: vec!["notebooks/explore.ipynb".into()] })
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
        "*.tsv",
        vec![FoundEntry {
            path: "a.tsv".into(),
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
