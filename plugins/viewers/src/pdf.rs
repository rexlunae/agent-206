//! Bounded pure-Rust PDF inspector and text extractor.
//!
//! Parses PDF header/version, trailer/catalog/page tree, `/Info` metadata,
//! and extracts text from uncompressed, `/FlateDecode`, and `/ASCIIHexDecode`
//! content streams (`BT`..`ET`, `Tj`/`TJ`/`'`/`"`). Reports encrypted,
//! scanned/image-only, unsupported compression filters, and unmapped CMap/CID
//! font encodings honestly without fabricating text.
#![forbid(unsafe_code)]

use crate::{error::ViewerError, host::MAX_DOCUMENT_BYTES};
use std::collections::{BTreeMap, BTreeSet};

/// Maximum raw PDF size accepted by the viewer (matches gateway `ReadFile` cap).
pub const MAX_PDF_BYTES: usize = MAX_DOCUMENT_BYTES;
pub const DEFAULT_MAX_PAGES: i64 = 10;
pub const MAX_PAGES_LIMIT: i64 = 100;

const MAX_PARSE_DEPTH: usize = 32;
const MAX_COLLECTION_ITEMS: usize = 8_192;
const MAX_PAGES_COLLECTED: usize = 10_000;
const MAX_STREAM_DECOMPRESSED: usize = 1024 * 1024;
const MAX_TOTAL_DECOMPRESSED: usize = 4 * 1024 * 1024;
const MAX_OBJSTM_PARSE: usize = 16;
const MAX_GSTATE_DEPTH: usize = 64;
const MAX_FORM_DEPTH: usize = 8;
const MAX_FORMS_PER_PAGE: usize = 128;
const MAX_WORK: u64 = 15_000_000;

/// Options for inspecting and extracting pages from a PDF.
#[derive(Debug, Clone, Copy)]
pub struct PdfOptions {
    /// 1-based start page.
    pub start_page: usize,
    pub max_pages: usize,
}

/// Optional document metadata read from the trailer's `/Info` dictionary.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PdfMetadata {
    pub title: Option<String>,
    pub author: Option<String>,
    pub subject: Option<String>,
    pub creator: Option<String>,
    pub producer: Option<String>,
}

/// Extracted text for one requested page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageExtraction {
    /// 1-based page number.
    pub page: usize,
    pub text: String,
    pub has_images: bool,
}

/// Structured result of inspecting a PDF file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfInspection {
    pub version: String,
    pub page_count: usize,
    pub encrypted: bool,
    pub metadata: PdfMetadata,
    pub extractable_text_pages: usize,
    pub pages: Vec<PageExtraction>,
    pub notes: Vec<String>,
    pub work_truncated: bool,
}

/// Inspect a PDF and render structured tool output.
pub fn read(path: &str, bytes: &[u8], options: PdfOptions) -> Result<String, ViewerError> {
    let report = inspect(path, bytes, options)?;
    let mut out = vec![
        format!("path: {path}"),
        format!("pdf_version: {}", report.version),
        format!("page_count: {}", report.page_count),
        format!("encrypted: {}", report.encrypted),
        format!("extractable_text_pages: {}", report.extractable_text_pages),
    ];

    if let Some(title) = &report.metadata.title {
        out.push(format!("title: {title}"));
    }
    if let Some(author) = &report.metadata.author {
        out.push(format!("author: {author}"));
    }
    if let Some(subject) = &report.metadata.subject {
        out.push(format!("subject: {subject}"));
    }
    if let Some(creator) = &report.metadata.creator {
        out.push(format!("creator: {creator}"));
    }
    if let Some(producer) = &report.metadata.producer {
        out.push(format!("producer: {producer}"));
    }

    if !report.notes.is_empty() {
        out.push("notes:".into());
        for note in &report.notes {
            out.push(format!("- {note}"));
        }
    }

    if !report.encrypted {
        if report.page_count > 0 && options.start_page > report.page_count {
            out.push(String::new());
            out.push(format!(
                "start_page {} is past the document's {} page(s)",
                options.start_page, report.page_count
            ));
        } else {
            for page in &report.pages {
                out.push(String::new());
                out.push(format!("--- Page {} ---", page.page));
                if page.text.is_empty() {
                    if page.has_images {
                        out.push("(no extractable text; page contains image objects)".into());
                    } else {
                        out.push("(no extractable text)".into());
                    }
                } else {
                    out.push(page.text.clone());
                }
            }
            let last_page = report.pages.last().map_or(0, |p| p.page);
            if last_page > 0 && last_page < report.page_count && !report.work_truncated {
                out.push(String::new());
                out.push(format!(
                    "[more pages follow: pass start_page={} to continue]",
                    last_page + 1
                ));
            }
        }
    }

    Ok(out.join("\n"))
}

/// Inspect a PDF file and return structured metadata, page text and honest notes.
pub fn inspect(
    path: &str,
    bytes: &[u8],
    options: PdfOptions,
) -> Result<PdfInspection, ViewerError> {
    if bytes.len() > MAX_PDF_BYTES {
        return Err(ViewerError::TooLarge {
            path: path.into(),
            size: bytes.len(),
            limit: MAX_PDF_BYTES,
        });
    }
    let version = parse_header_version(path, bytes)?;
    let mut doc = PdfDoc::index(bytes);

    let encrypted = doc
        .trailer
        .get("Encrypt")
        .is_some_and(|val| !matches!(val, PdfVal::Null));

    let mut notes = Vec::new();
    let metadata = if encrypted {
        notes.push(
            "PDF is encrypted; text extraction is not supported for encrypted documents.".into(),
        );
        // Only read /Info when explicitly unencrypted (/EncryptMetadata false).
        let encrypt_metadata = doc
            .resolve_dict_entry(&doc.trailer.clone(), "Encrypt")
            .and_then(|d| d.get("EncryptMetadata").cloned())
            .and_then(|v| match v {
                PdfVal::Bool(b) => Some(b),
                _ => None,
            })
            .unwrap_or(true);
        if encrypt_metadata {
            PdfMetadata::default()
        } else {
            doc.read_metadata()
        }
    } else {
        doc.read_metadata()
    };

    let (page_refs, declared_count) = doc.collect_pages();
    let page_count = if !page_refs.is_empty() {
        page_refs.len()
    } else {
        declared_count.unwrap_or(0)
    };

    if page_count == 0 && !encrypted {
        notes.push("could not locate any pages in the PDF catalog/page tree".into());
    }

    if encrypted {
        return Ok(PdfInspection {
            version,
            page_count,
            encrypted: true,
            metadata,
            extractable_text_pages: 0,
            pages: Vec::new(),
            notes,
            work_truncated: doc.work >= MAX_WORK,
        });
    }

    let start_idx = options.start_page.saturating_sub(1);
    let end_idx = start_idx
        .saturating_add(options.max_pages)
        .min(page_refs.len());

    let mut pages = Vec::new();
    let mut extractable_text_pages = 0usize;

    for (offset, page_entry) in page_refs
        .iter()
        .enumerate()
        .skip(start_idx)
        .take(end_idx.saturating_sub(start_idx))
    {
        if doc.work >= MAX_WORK {
            notes.push("stopped early at guest work budget".into());
            break;
        }
        let page_num = offset + 1;
        let outcome = doc.extract_page(page_num, page_entry);
        notes.extend(outcome.notes);
        if !outcome.text.is_empty() {
            extractable_text_pages += 1;
        }
        pages.push(PageExtraction {
            page: page_num,
            text: outcome.text,
            has_images: outcome.has_images,
        });
    }

    dedup_preserve_order(&mut notes);

    Ok(PdfInspection {
        version,
        page_count,
        encrypted: false,
        metadata,
        extractable_text_pages,
        pages,
        notes,
        work_truncated: doc.work >= MAX_WORK,
    })
}

fn parse_header_version(path: &str, bytes: &[u8]) -> Result<String, ViewerError> {
    let search_len = bytes.len().min(1024);
    let head = &bytes[..search_len];
    let Some(pos) = find_subslice(head, b"%PDF-") else {
        return Err(ViewerError::InvalidPdf {
            path: path.into(),
            reason: "missing %PDF- header".into(),
        });
    };
    let rest = &head[pos + 5..];
    let ver_end = rest
        .iter()
        .position(|&b| !b.is_ascii_digit() && b != b'.')
        .unwrap_or(rest.len());
    let version = std::str::from_utf8(&rest[..ver_end]).unwrap_or("");
    if version.is_empty() || !version.contains('.') {
        return Err(ViewerError::InvalidPdf {
            path: path.into(),
            reason: "malformed %PDF- version header".into(),
        });
    }
    Ok(version.to_string())
}

#[derive(Debug, Clone)]
enum PdfVal {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    Name(String),
    Str(Vec<u8>),
    Array(Vec<PdfVal>),
    Dict(BTreeMap<String, PdfVal>),
    Ref(u32),
    Stream {
        dict: BTreeMap<String, PdfVal>,
        start: usize,
        end: usize,
    },
}

impl PdfVal {
    fn as_dict(&self) -> Option<&BTreeMap<String, PdfVal>> {
        match self {
            Self::Dict(d) | Self::Stream { dict: d, .. } => Some(d),
            _ => None,
        }
    }

    fn as_name(&self) -> Option<&str> {
        match self {
            Self::Name(n) => Some(n.as_str()),
            _ => None,
        }
    }

    fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(n) => Some(*n),
            _ => None,
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(n) => Some(*n as f64),
            Self::Real(f) => Some(*f),
            _ => None,
        }
    }
}

struct PageEntry {
    obj_id: u32,
    inherited_resources: Option<PdfVal>,
}

struct PageOutcome {
    text: String,
    has_images: bool,
    notes: Vec<String>,
}

struct PdfDoc<'a> {
    bytes: &'a [u8],
    /// Indirect object number -> byte range of the object body (`obj` .. `endobj`).
    objects: BTreeMap<u32, (usize, usize)>,
    /// Objects unpacked lazily from `/Type /ObjStm` compressed object streams.
    compressed_objects: BTreeMap<u32, PdfVal>,
    objstm_ids: Vec<u32>,
    objstm_loaded: bool,
    trailer: BTreeMap<String, PdfVal>,
    decompressed_total: usize,
    work: u64,
}

impl<'a> PdfDoc<'a> {
    fn index(bytes: &'a [u8]) -> Self {
        let mut doc = Self {
            bytes,
            objects: BTreeMap::new(),
            compressed_objects: BTreeMap::new(),
            objstm_ids: Vec::new(),
            objstm_loaded: false,
            trailer: BTreeMap::new(),
            decompressed_total: 0,
            work: 0,
        };
        doc.scan_top_level();
        doc
    }

    fn charge(&mut self, units: u64) {
        self.work = self.work.saturating_add(units);
    }

    fn scan_top_level(&mut self) {
        let bytes = self.bytes;
        let mut pos = 0usize;
        while pos < bytes.len() && self.work < MAX_WORK {
            pos = skip_ws_and_comments(bytes, pos);
            if pos >= bytes.len() {
                break;
            }
            self.charge(4);

            // Check for `trailer` keyword.
            if bytes[pos..].starts_with(b"trailer")
                && is_keyword_boundary(bytes, pos + b"trailer".len())
            {
                let after = skip_ws_and_comments(bytes, pos + b"trailer".len());
                let mut parser = Parser::new(bytes, after);
                if let Some(PdfVal::Dict(dict)) = parser.parse_value(0) {
                    for (k, v) in dict {
                        self.trailer.insert(k, v);
                    }
                    pos = parser.pos;
                    continue;
                }
            }

            // Check for `N G obj`.
            if let Some((obj_num, body_start)) = match_obj_header(bytes, pos) {
                let body_end = find_obj_end(bytes, body_start);
                self.objects.insert(obj_num, (body_start, body_end));

                // Peek briefly for `/XRef` or `/ObjStm` without parsing binary payloads.
                let header_peek_end = body_start.saturating_add(512).min(body_end);
                let header_slice = &bytes[body_start..header_peek_end];
                if find_subslice(header_slice, b"/XRef").is_some() {
                    let mut parser = Parser::new(&bytes[..body_end], body_start);
                    if let Some(val) = parser.parse_value(0)
                        && let Some(dict) = val.as_dict()
                        && dict.get("Type").and_then(PdfVal::as_name) == Some("XRef")
                    {
                        for key in ["Root", "Info", "Encrypt", "Size"] {
                            if let Some(entry) = dict.get(key) {
                                self.trailer.insert(key.into(), entry.clone());
                            }
                        }
                    }
                } else if find_subslice(header_slice, b"/ObjStm").is_some()
                    && self.objstm_ids.len() < MAX_OBJSTM_PARSE
                {
                    self.objstm_ids.push(obj_num);
                }

                pos = body_end;
                if bytes[pos..].starts_with(b"endobj") {
                    pos += b"endobj".len();
                }
                continue;
            }

            // Advance to next line / token.
            pos = advance_to_next_line(bytes, pos);
        }
    }

    fn load_object(&mut self, obj_num: u32) -> Option<PdfVal> {
        if let Some(&(start, end)) = self.objects.get(&obj_num) {
            self.charge(30);
            let mut parser = Parser::new(&self.bytes[..end], start);
            return parser.parse_value(0);
        }
        if !self.objstm_loaded && !self.objstm_ids.is_empty() {
            self.objstm_loaded = true;
            let ids = self.objstm_ids.clone();
            for id in ids {
                if self.work >= MAX_WORK {
                    break;
                }
                self.load_objstm(id);
            }
        }
        self.compressed_objects.get(&obj_num).cloned()
    }

    fn load_objstm(&mut self, obj_num: u32) {
        let Some(val) = self.load_direct_object(obj_num) else {
            return;
        };
        let PdfVal::Stream { dict, start, end } = val else {
            return;
        };
        if dict.get("Type").and_then(PdfVal::as_name) != Some("ObjStm") {
            return;
        }
        let Some(count) = dict
            .get("N")
            .and_then(PdfVal::as_i64)
            .and_then(|n| usize::try_from(n).ok())
        else {
            return;
        };
        let Some(first) = dict
            .get("First")
            .and_then(PdfVal::as_i64)
            .and_then(|n| usize::try_from(n).ok())
        else {
            return;
        };
        let Ok(decoded) = self.decode_stream(&dict, start, end) else {
            return;
        };
        if first > decoded.len() {
            return;
        }
        let mut header_parser = Parser::new(&decoded[..first], 0);
        let mut entries = Vec::new();
        for _ in 0..count.min(2048) {
            let Some(PdfVal::Int(id)) = header_parser.parse_value(0) else {
                break;
            };
            let Some(PdfVal::Int(offset)) = header_parser.parse_value(0) else {
                break;
            };
            if let (Ok(id), Ok(offset)) = (u32::try_from(id), usize::try_from(offset)) {
                entries.push((id, offset));
            }
        }
        let body = &decoded[first..];
        for (id, offset) in entries {
            if offset >= body.len() || self.work >= MAX_WORK {
                break;
            }
            self.charge(20);
            let mut p = Parser::new(body, offset);
            if let Some(obj) = p.parse_value(0) {
                self.compressed_objects.insert(id, obj);
            }
        }
    }

    fn load_direct_object(&mut self, obj_num: u32) -> Option<PdfVal> {
        let &(start, end) = self.objects.get(&obj_num)?;
        self.charge(30);
        let mut parser = Parser::new(&self.bytes[..end], start);
        parser.parse_value(0)
    }

    fn resolve_with_id(&mut self, val: &PdfVal) -> Option<(Option<u32>, PdfVal)> {
        let mut current = val.clone();
        let mut last_id = None;
        for _ in 0..8 {
            match current {
                PdfVal::Ref(num) => {
                    last_id = Some(num);
                    current = self.load_object(num)?;
                }
                other => return Some((last_id, other)),
            }
        }
        None
    }

    fn resolve(&mut self, val: &PdfVal) -> Option<PdfVal> {
        self.resolve_with_id(val).map(|(_, v)| v)
    }

    fn resolve_dict_entry(
        &mut self,
        dict: &BTreeMap<String, PdfVal>,
        key: &str,
    ) -> Option<BTreeMap<String, PdfVal>> {
        let raw = dict.get(key)?.clone();
        let resolved = self.resolve(&raw)?;
        resolved.as_dict().cloned()
    }

    fn read_metadata(&mut self) -> PdfMetadata {
        let Some(info_ref) = self.trailer.get("Info").cloned() else {
            return PdfMetadata::default();
        };
        let Some(info_val) = self.resolve(&info_ref) else {
            return PdfMetadata::default();
        };
        let Some(dict) = info_val.as_dict().cloned() else {
            return PdfMetadata::default();
        };
        let mut get_str = |key: &str| -> Option<String> {
            let val = dict.get(key)?;
            let resolved = self.resolve(val)?;
            let PdfVal::Str(bytes) = resolved else {
                return None;
            };
            let decoded = decode_pdf_text_string(&bytes);
            let trimmed = decoded.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        };
        PdfMetadata {
            title: get_str("Title"),
            author: get_str("Author"),
            subject: get_str("Subject"),
            creator: get_str("Creator"),
            producer: get_str("Producer"),
        }
    }

    fn collect_pages(&mut self) -> (Vec<PageEntry>, Option<usize>) {
        let Some(root_ref) = self.trailer.get("Root").cloned() else {
            return (Vec::new(), None);
        };
        let Some(root_val) = self.resolve(&root_ref) else {
            return (Vec::new(), None);
        };
        let Some(root_dict) = root_val.as_dict() else {
            return (Vec::new(), None);
        };
        let Some(pages_ref) = root_dict.get("Pages").cloned() else {
            return (Vec::new(), None);
        };
        let declared_count = self
            .resolve(&pages_ref)
            .and_then(|v| {
                v.as_dict()
                    .and_then(|d| d.get("Count"))
                    .and_then(PdfVal::as_i64)
            })
            .and_then(|n| usize::try_from(n).ok());

        let mut pages = Vec::new();
        let mut visited = BTreeSet::new();
        self.walk_pages(&pages_ref, None, 0, &mut visited, &mut pages);
        (pages, declared_count)
    }

    fn walk_pages(
        &mut self,
        node_ref: &PdfVal,
        inherited_resources: Option<&PdfVal>,
        depth: usize,
        visited: &mut BTreeSet<u32>,
        out: &mut Vec<PageEntry>,
    ) {
        if depth > 64 || out.len() >= MAX_PAGES_COLLECTED || self.work >= MAX_WORK {
            return;
        }
        let obj_id = match node_ref {
            PdfVal::Ref(id) => {
                if !visited.insert(*id) {
                    return;
                }
                *id
            }
            _ => 0,
        };
        let Some(node) = self.resolve(node_ref) else {
            return;
        };
        let Some(dict) = node.as_dict().cloned() else {
            return;
        };
        let resources = dict
            .get("Resources")
            .cloned()
            .or_else(|| inherited_resources.cloned());
        match dict.get("Type").and_then(PdfVal::as_name) {
            Some("Page") => {
                out.push(PageEntry {
                    obj_id,
                    inherited_resources: resources,
                });
            }
            Some("Pages") => {
                if let Some(kids_val) = dict.get("Kids").and_then(|k| self.resolve(k))
                    && let PdfVal::Array(kids) = kids_val
                {
                    for kid in kids {
                        self.walk_pages(&kid, resources.as_ref(), depth + 1, visited, out);
                    }
                }
            }
            _ => {
                // Fallback if `/Type` is omitted on a node with `/Kids`.
                if let Some(kids_val) = dict.get("Kids").and_then(|k| self.resolve(k))
                    && let PdfVal::Array(kids) = kids_val
                {
                    for kid in kids {
                        self.walk_pages(&kid, resources.as_ref(), depth + 1, visited, out);
                    }
                }
            }
        }
    }

    fn extract_page(&mut self, page_num: usize, entry: &PageEntry) -> PageOutcome {
        let mut notes = Vec::new();
        let Some(page_val) = self.load_object(entry.obj_id) else {
            notes.push(format!("page {page_num} object could not be resolved"));
            return PageOutcome {
                text: String::new(),
                has_images: false,
                notes,
            };
        };
        let Some(page_dict) = page_val.as_dict().cloned() else {
            notes.push(format!("page {page_num} is not a dictionary"));
            return PageOutcome {
                text: String::new(),
                has_images: false,
                notes,
            };
        };

        let resources_dict = page_dict
            .get("Resources")
            .or(entry.inherited_resources.as_ref())
            .and_then(|v| self.resolve(v))
            .and_then(|v| v.as_dict().cloned())
            .unwrap_or_default();

        let (fonts, font_notes) = self.load_page_fonts(page_num, &resources_dict);
        notes.extend(font_notes);
        let has_images = self.page_has_images(&resources_dict);

        let content_streams = match page_dict.get("Contents").cloned() {
            None => Vec::new(),
            Some(val) => match self.resolve(&val) {
                Some(PdfVal::Array(items)) => items,
                Some(other) => vec![other],
                None => Vec::new(),
            },
        };

        let mut combined_stream = Vec::new();
        let mut had_unsupported_filter = false;

        for item in content_streams {
            if self.work >= MAX_WORK {
                notes.push("stopped early at guest work budget".into());
                break;
            }
            let Some(resolved) = self.resolve(&item) else {
                continue;
            };
            let PdfVal::Stream { dict, start, end } = resolved else {
                continue;
            };
            match self.decode_stream(&dict, start, end) {
                Ok(decoded) => {
                    if !combined_stream.is_empty() {
                        combined_stream.push(b'\n');
                    }
                    combined_stream.extend_from_slice(&decoded);
                }
                Err(StreamError::UnsupportedFilter(name)) => {
                    had_unsupported_filter = true;
                    notes.push(format!(
                        "page {page_num} uses unsupported stream compression/filter /{name}"
                    ));
                }
                Err(StreamError::UnsupportedPredictor(pred)) => {
                    had_unsupported_filter = true;
                    notes.push(format!(
                        "page {page_num} uses unsupported FlateDecode predictor {pred}"
                    ));
                }
                Err(StreamError::TooLarge) => {
                    notes.push(format!(
                        "page {page_num} content stream exceeds viewer decompression limit"
                    ));
                }
                Err(StreamError::Corrupt(reason)) => {
                    notes.push(format!(
                        "page {page_num} content stream could not be decoded: {reason}"
                    ));
                }
            }
        }

        let mut ctx = PageExtractCtx {
            page_num,
            out: String::new(),
            has_images,
            used_unmapped_cid: false,
            unsupported_encodings: BTreeSet::new(),
            used_unmapped_glyphs: false,
            had_skipped_or_unsupported_stream: had_unsupported_filter,
            notes,
            active_forms: BTreeSet::new(),
            form_invocations: 0,
        };

        self.extract_content_stream(&combined_stream, &resources_dict, &fonts, None, 0, &mut ctx);

        let text = normalize_extracted_text(&ctx.out);
        if ctx.used_unmapped_cid {
            ctx.notes.push(format!(
                "page {page_num} uses CID/Identity font encoding without a supported ToUnicode CMap; text may be incomplete or non-extractable"
            ));
        }
        for enc in &ctx.unsupported_encodings {
            ctx.notes.push(format!(
                "page {page_num} uses unsupported font encoding /{enc} without a ToUnicode CMap; text may be incomplete or non-extractable"
            ));
        }
        if ctx.used_unmapped_glyphs {
            ctx.notes.push(format!(
                "page {page_num} contains character codes with unmapped glyph names in its font encoding; some characters were omitted"
            ));
        }

        let has_known_gap = ctx.had_skipped_or_unsupported_stream
            || ctx.used_unmapped_cid
            || !ctx.unsupported_encodings.is_empty()
            || ctx.used_unmapped_glyphs;

        if text.is_empty() {
            if ctx.has_images && !has_known_gap {
                ctx.notes.push(format!(
                    "page {page_num} contains image objects and no extractable text (likely scanned/image-only)"
                ));
            } else if !has_known_gap && !ctx.has_images {
                ctx.notes
                    .push(format!("page {page_num} contains no extractable text"));
            }
        }

        PageOutcome {
            text,
            has_images: ctx.has_images,
            notes: ctx.notes,
        }
    }

    fn load_page_fonts(
        &mut self,
        page_num: usize,
        resources: &BTreeMap<String, PdfVal>,
    ) -> (BTreeMap<String, FontInfo>, Vec<String>) {
        let mut fonts = BTreeMap::new();
        let mut notes = Vec::new();
        let Some(font_dict) = self.resolve_dict_entry(resources, "Font") else {
            return (fonts, notes);
        };
        for (name, val) in font_dict {
            if self.work >= MAX_WORK {
                break;
            }
            let Some(resolved) = self.resolve(&val) else {
                continue;
            };
            let Some(dict) = resolved.as_dict().cloned() else {
                continue;
            };
            let subtype = dict.get("Subtype").and_then(PdfVal::as_name);
            let base_font = dict.get("BaseFont").and_then(PdfVal::as_name);
            let encoding_val = dict.get("Encoding").and_then(|v| self.resolve(v));

            let mut to_unicode = None;
            if let Some(tu_ref) = dict.get("ToUnicode").cloned()
                && let Some(PdfVal::Stream {
                    dict: tu_dict,
                    start,
                    end,
                }) = self.resolve(&tu_ref)
            {
                match self.decode_stream(&tu_dict, start, end) {
                    Ok(cmap_bytes) => {
                        let map = parse_to_unicode_cmap(&cmap_bytes);
                        if !map.is_empty() {
                            to_unicode = Some(map);
                        } else {
                            notes.push(format!(
                                "page {page_num} font /{name} has a ToUnicode CMap with no recognized character mappings"
                            ));
                        }
                    }
                    Err(StreamError::UnsupportedFilter(filter)) => {
                        notes.push(format!(
                            "page {page_num} font /{name} ToUnicode stream uses unsupported filter /{filter}"
                        ));
                    }
                    Err(_) => {
                        notes.push(format!(
                            "page {page_num} font /{name} ToUnicode stream could not be decoded"
                        ));
                    }
                }
            }

            let encoding = self.resolve_font_encoding(subtype, base_font, encoding_val.as_ref());
            fonts.insert(
                name,
                FontInfo {
                    to_unicode,
                    encoding,
                },
            );
        }
        (fonts, notes)
    }

    fn resolve_font_encoding(
        &mut self,
        subtype: Option<&str>,
        base_font: Option<&str>,
        encoding_val: Option<&PdfVal>,
    ) -> FontEncoding {
        if matches!(subtype, Some("Type0")) {
            return FontEncoding::UnmappedCid;
        }
        match encoding_val {
            Some(PdfVal::Name(enc_name)) => match enc_name.as_str() {
                "WinAnsiEncoding" => FontEncoding::Simple {
                    base: Some(BaseEncoding::WinAnsi),
                    differences: BTreeMap::new(),
                },
                "MacRomanEncoding" => FontEncoding::Simple {
                    base: Some(BaseEncoding::MacRoman),
                    differences: BTreeMap::new(),
                },
                "StandardEncoding" => FontEncoding::Simple {
                    base: Some(BaseEncoding::Standard),
                    differences: BTreeMap::new(),
                },
                "PDFDocEncoding" => FontEncoding::Simple {
                    base: Some(BaseEncoding::PdfDoc),
                    differences: BTreeMap::new(),
                },
                "Identity-H" | "Identity-V" => FontEncoding::UnmappedCid,
                other => FontEncoding::Unsupported(other.to_string()),
            },
            Some(PdfVal::Dict(enc_dict)) => {
                let base = match enc_dict.get("BaseEncoding").and_then(|v| self.resolve(v)) {
                    None => {
                        if is_symbolic_base_font(base_font) {
                            None
                        } else {
                            Some(BaseEncoding::Standard)
                        }
                    }
                    Some(PdfVal::Name(base_name)) => match base_name.as_str() {
                        "WinAnsiEncoding" => Some(BaseEncoding::WinAnsi),
                        "MacRomanEncoding" => Some(BaseEncoding::MacRoman),
                        "StandardEncoding" => Some(BaseEncoding::Standard),
                        "PDFDocEncoding" => Some(BaseEncoding::PdfDoc),
                        other => return FontEncoding::Unsupported(other.to_string()),
                    },
                    Some(_) => return FontEncoding::Unsupported("Encoding".to_string()),
                };

                let mut differences = BTreeMap::new();
                if let Some(diffs_val) = enc_dict.get("Differences").and_then(|v| self.resolve(v))
                    && let PdfVal::Array(items) = diffs_val
                {
                    let mut current_code: Option<u32> = None;
                    for item in items {
                        match item {
                            PdfVal::Int(n) => {
                                current_code = u8::try_from(n).ok().map(u32::from);
                            }
                            PdfVal::Name(glyph) => {
                                if let Some(code) = current_code {
                                    if let Ok(byte) = u8::try_from(code) {
                                        differences.insert(byte, glyph_name_to_unicode(&glyph));
                                    }
                                    current_code = code.checked_add(1);
                                }
                            }
                            _ => {}
                        }
                    }
                }

                if base.is_none() && differences.is_empty() {
                    FontEncoding::Unsupported(base_font.unwrap_or("symbolic").to_string())
                } else {
                    FontEncoding::Simple { base, differences }
                }
            }
            None => {
                if is_symbolic_base_font(base_font) {
                    FontEncoding::Unsupported(base_font.unwrap_or("symbolic").to_string())
                } else if matches!(subtype, Some("Type3")) {
                    FontEncoding::Unsupported("Type3".to_string())
                } else {
                    FontEncoding::Simple {
                        base: Some(BaseEncoding::Standard),
                        differences: BTreeMap::new(),
                    }
                }
            }
            Some(_) => FontEncoding::Unsupported("Encoding".to_string()),
        }
    }

    fn page_has_images(&mut self, resources: &BTreeMap<String, PdfVal>) -> bool {
        let Some(xobjs) = self.resolve_dict_entry(resources, "XObject") else {
            return false;
        };
        for (_, val) in xobjs {
            if let Some(resolved) = self.resolve(&val)
                && let Some(dict) = resolved.as_dict()
                && dict.get("Subtype").and_then(PdfVal::as_name) == Some("Image")
            {
                return true;
            }
        }
        false
    }

    fn decode_stream(
        &mut self,
        dict: &BTreeMap<String, PdfVal>,
        start: usize,
        end: usize,
    ) -> Result<Vec<u8>, StreamError> {
        let raw = self.bytes.get(start..end).unwrap_or_default();
        let filters = extract_filters(dict, |v| self.resolve(v));
        if filters.is_empty() {
            if raw.len() > MAX_STREAM_DECOMPRESSED
                || self.decompressed_total + raw.len() > MAX_TOTAL_DECOMPRESSED
            {
                return Err(StreamError::TooLarge);
            }
            self.decompressed_total += raw.len();
            return Ok(raw.to_vec());
        }

        let predictor = dict
            .get("DecodeParms")
            .and_then(|v| self.resolve(v))
            .and_then(|v| {
                v.as_dict()
                    .and_then(|d| d.get("Predictor"))
                    .and_then(PdfVal::as_i64)
            })
            .unwrap_or(1);

        let mut data = raw.to_vec();
        for filter in filters {
            match filter.as_str() {
                "FlateDecode" | "Fl" => {
                    if predictor > 1 {
                        return Err(StreamError::UnsupportedPredictor(predictor));
                    }
                    let budget = MAX_TOTAL_DECOMPRESSED
                        .saturating_sub(self.decompressed_total)
                        .min(MAX_STREAM_DECOMPRESSED);
                    if budget == 0 {
                        return Err(StreamError::TooLarge);
                    }
                    self.charge((data.len() as u64).saturating_mul(20));
                    let inflated =
                        miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&data, budget)
                            .map_err(|err| match err.status {
                                miniz_oxide::inflate::TINFLStatus::HasMoreOutput => {
                                    StreamError::TooLarge
                                }
                                status => StreamError::Corrupt(format!("zlib error ({status:?})")),
                            })?;
                    self.decompressed_total += inflated.len();
                    data = inflated;
                }
                "ASCIIHexDecode" | "AHx" => {
                    data = decode_ascii_hex(&data);
                }
                other => {
                    return Err(StreamError::UnsupportedFilter(other.to_string()));
                }
            }
        }
        Ok(data)
    }
}

enum StreamError {
    UnsupportedFilter(String),
    UnsupportedPredictor(i64),
    TooLarge,
    Corrupt(String),
}

fn extract_filters<F>(dict: &BTreeMap<String, PdfVal>, mut resolve: F) -> Vec<String>
where
    F: FnMut(&PdfVal) -> Option<PdfVal>,
{
    let Some(val) = dict.get("Filter") else {
        return Vec::new();
    };
    let Some(resolved) = resolve(val) else {
        return Vec::new();
    };
    match resolved {
        PdfVal::Name(name) => vec![name],
        PdfVal::Array(items) => items
            .iter()
            .filter_map(|item| resolve(item).and_then(|v| v.as_name().map(str::to_string)))
            .collect(),
        _ => Vec::new(),
    }
}

fn decode_ascii_hex(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() / 2);
    let mut high: Option<u8> = None;
    for &b in input {
        if b == b'>' {
            break;
        }
        let Some(nib) = hex_nibble(b) else {
            continue;
        };
        if let Some(hi) = high.take() {
            out.push((hi << 4) | nib);
        } else {
            high = Some(nib);
        }
    }
    if let Some(hi) = high {
        out.push(hi << 4);
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BaseEncoding {
    WinAnsi,
    MacRoman,
    Standard,
    PdfDoc,
}

#[derive(Debug, Clone)]
enum FontEncoding {
    Simple {
        base: Option<BaseEncoding>,
        differences: BTreeMap<u8, Option<String>>,
    },
    UnmappedCid,
    Unsupported(String),
}

#[derive(Debug)]
struct FontInfo {
    to_unicode: Option<ToUnicodeMap>,
    encoding: FontEncoding,
}

fn is_symbolic_base_font(base_font: Option<&str>) -> bool {
    let Some(raw) = base_font else {
        return false;
    };
    let name = raw.rsplit_once('+').map_or(raw, |(_, rest)| rest);
    matches!(name, "Symbol" | "ZapfDingbats")
}

#[derive(Debug, Default)]
struct ToUnicodeMap {
    /// Map from codepoint key (1-byte or 2-byte big-endian) + code byte width -> Unicode string.
    one_byte: BTreeMap<u8, String>,
    two_byte: BTreeMap<u16, String>,
}

impl ToUnicodeMap {
    fn is_empty(&self) -> bool {
        self.one_byte.is_empty() && self.two_byte.is_empty()
    }

    fn decode(&self, bytes: &[u8]) -> String {
        let mut out = String::new();
        let mut i = 0;
        let prefer_two = !self.two_byte.is_empty() && self.one_byte.is_empty();
        while i < bytes.len() {
            if (prefer_two || !self.two_byte.is_empty()) && i + 1 < bytes.len() {
                let key = u16::from_be_bytes([bytes[i], bytes[i + 1]]);
                if let Some(mapped) = self.two_byte.get(&key) {
                    out.push_str(mapped);
                    i += 2;
                    continue;
                }
            }
            if let Some(mapped) = self.one_byte.get(&bytes[i]) {
                out.push_str(mapped);
                i += 1;
                continue;
            }
            if prefer_two && i + 1 < bytes.len() {
                i += 2;
            } else {
                if bytes[i].is_ascii_graphic() || bytes[i] == b' ' {
                    out.push(char::from(bytes[i]));
                }
                i += 1;
            }
        }
        out
    }
}

/// Parse simple `beginbfchar`/`endbfchar` and `beginbfrange`/`endbfrange` sections
/// from a PDF `/ToUnicode` CMap stream.
fn parse_to_unicode_cmap(bytes: &[u8]) -> ToUnicodeMap {
    let mut map = ToUnicodeMap::default();
    let mut pos = 0;
    let mut tokens: Vec<CMapTok> = Vec::new();
    while pos < bytes.len() && tokens.len() < 16_384 {
        pos = skip_ws_and_comments(bytes, pos);
        if pos >= bytes.len() {
            break;
        }
        if bytes[pos] == b'<' && bytes.get(pos + 1) != Some(&b'<') {
            let mut p = Parser::new(bytes, pos);
            if let Some(PdfVal::Str(hex)) = p.parse_hex_string() {
                tokens.push(CMapTok::Hex(hex));
                pos = p.pos;
                continue;
            }
        }
        if bytes[pos] == b'[' {
            tokens.push(CMapTok::LBracket);
            pos += 1;
            continue;
        }
        if bytes[pos] == b']' {
            tokens.push(CMapTok::RBracket);
            pos += 1;
            continue;
        }
        let start = pos;
        while pos < bytes.len() && !is_ws(bytes[pos]) && !is_delim(bytes[pos]) {
            pos += 1;
        }
        if pos == start {
            pos += 1;
        } else if let Ok(word) = std::str::from_utf8(&bytes[start..pos]) {
            tokens.push(CMapTok::Word(word.to_string()));
        }
    }

    let mut i = 0;
    while i < tokens.len() {
        match &tokens[i] {
            CMapTok::Word(w) if w == "beginbfchar" => {
                i += 1;
                while i + 1 < tokens.len() {
                    if matches!(&tokens[i], CMapTok::Word(w) if w == "endbfchar") {
                        i += 1;
                        break;
                    }
                    if let (CMapTok::Hex(src), CMapTok::Hex(dst)) = (&tokens[i], &tokens[i + 1]) {
                        insert_cmap_entry(&mut map, src, &decode_utf16be_raw(dst));
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
            CMapTok::Word(w) if w == "beginbfrange" => {
                i += 1;
                while i + 2 < tokens.len() {
                    if matches!(&tokens[i], CMapTok::Word(w) if w == "endbfrange") {
                        i += 1;
                        break;
                    }
                    let (CMapTok::Hex(start_hex), CMapTok::Hex(end_hex)) =
                        (&tokens[i], &tokens[i + 1])
                    else {
                        i += 1;
                        continue;
                    };
                    let start_code = hex_bytes_to_u32(start_hex);
                    let end_code = hex_bytes_to_u32(end_hex);
                    let width = start_hex.len();
                    if end_code < start_code || end_code - start_code > 512 {
                        i += 3;
                        continue;
                    }
                    match &tokens[i + 2] {
                        CMapTok::Hex(dst_hex) => {
                            let base_uni = hex_bytes_to_u32(dst_hex);
                            for offset in 0..=(end_code - start_code) {
                                if let Some(ch) = char::from_u32(base_uni + offset) {
                                    insert_cmap_code(
                                        &mut map,
                                        width,
                                        start_code + offset,
                                        ch.to_string(),
                                    );
                                }
                            }
                            i += 3;
                        }
                        CMapTok::LBracket => {
                            let mut j = i + 3;
                            let mut code = start_code;
                            while j < tokens.len() {
                                match &tokens[j] {
                                    CMapTok::RBracket => {
                                        j += 1;
                                        break;
                                    }
                                    CMapTok::Hex(dst) if code <= end_code => {
                                        insert_cmap_code(
                                            &mut map,
                                            width,
                                            code,
                                            decode_utf16be_raw(dst),
                                        );
                                        code += 1;
                                        j += 1;
                                    }
                                    _ => j += 1,
                                }
                            }
                            i = j;
                        }
                        _ => i += 3,
                    }
                }
            }
            _ => i += 1,
        }
    }
    map
}

enum CMapTok {
    Hex(Vec<u8>),
    Word(String),
    LBracket,
    RBracket,
}

fn insert_cmap_entry(map: &mut ToUnicodeMap, src: &[u8], dst: &str) {
    if dst.is_empty() {
        return;
    }
    match src.len() {
        1 => {
            map.one_byte.insert(src[0], dst.to_string());
        }
        2 => {
            map.two_byte
                .insert(u16::from_be_bytes([src[0], src[1]]), dst.to_string());
        }
        _ => {}
    }
}

fn insert_cmap_code(map: &mut ToUnicodeMap, width: usize, code: u32, dst: String) {
    if dst.is_empty() {
        return;
    }
    if width == 1
        && let Ok(b) = u8::try_from(code)
    {
        map.one_byte.insert(b, dst);
    } else if width == 2
        && let Ok(u) = u16::try_from(code)
    {
        map.two_byte.insert(u, dst);
    }
}

fn hex_bytes_to_u32(bytes: &[u8]) -> u32 {
    let mut acc = 0u32;
    for &b in bytes.iter().take(4) {
        acc = (acc << 8) | u32::from(b);
    }
    acc
}

fn decode_utf16be_raw(bytes: &[u8]) -> String {
    if bytes.len() == 1 {
        return char::from(bytes[0]).to_string();
    }
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| u16::from_be_bytes(pair))
        .collect();
    String::from_utf16_lossy(&units)
}

struct PageExtractCtx {
    page_num: usize,
    out: String,
    has_images: bool,
    used_unmapped_cid: bool,
    unsupported_encodings: BTreeSet<String>,
    used_unmapped_glyphs: bool,
    had_skipped_or_unsupported_stream: bool,
    notes: Vec<String>,
    active_forms: BTreeSet<u32>,
    form_invocations: usize,
}

impl PdfDoc<'_> {
    /// Extract text from a decoded PDF content stream (`BT`..`ET`, `Tj`, `TJ`, `'`, `"`,
    /// positioning, `q`/`Q` graphics state font stack, and `Do` Form/Image XObjects).
    fn extract_content_stream(
        &mut self,
        stream: &[u8],
        resources: &BTreeMap<String, PdfVal>,
        fonts: &BTreeMap<String, FontInfo>,
        initial_font: Option<String>,
        form_depth: usize,
        ctx: &mut PageExtractCtx,
    ) {
        let mut parser = Parser::new(stream, 0);
        let mut operands: Vec<PdfVal> = Vec::new();
        let mut in_text = false;
        let mut current_font: Option<String> = initial_font;
        let mut font_stack: Vec<Option<String>> = Vec::new();
        let mut gstate_overflow = 0usize;
        let mut last_tm_y: Option<f64> = None;

        while parser.pos < stream.len() && self.work < MAX_WORK {
            parser.skip_ws();
            if parser.pos >= stream.len() {
                break;
            }
            self.charge(15);

            let b = stream[parser.pos];
            // Check whether next token is an operator (keyword) vs operand value.
            if is_operator_start(b) {
                let op = parser.read_keyword();
                match op.as_str() {
                    "q" => {
                        if font_stack.len() < MAX_GSTATE_DEPTH {
                            font_stack.push(current_font.clone());
                        } else {
                            gstate_overflow += 1;
                        }
                        operands.clear();
                    }
                    "Q" => {
                        if gstate_overflow > 0 {
                            gstate_overflow -= 1;
                        } else if let Some(saved_font) = font_stack.pop() {
                            current_font = saved_font;
                        }
                        operands.clear();
                    }
                    "Do" => {
                        if let Some(PdfVal::Name(xobj_name)) =
                            operands.iter().rev().find(|v| matches!(v, PdfVal::Name(_)))
                        {
                            let xobj_name = xobj_name.clone();
                            self.invoke_xobject(
                                &xobj_name,
                                resources,
                                fonts,
                                &current_font,
                                form_depth,
                                ctx,
                            );
                        }
                        operands.clear();
                    }
                    "BT" => {
                        in_text = true;
                        last_tm_y = None;
                        operands.clear();
                    }
                    "ET" => {
                        if in_text && !ctx.out.is_empty() && !ctx.out.ends_with('\n') {
                            ctx.out.push('\n');
                        }
                        in_text = false;
                        operands.clear();
                    }
                    "Tf" => {
                        if let Some(PdfVal::Name(font_name)) =
                            operands.iter().rev().find(|v| matches!(v, PdfVal::Name(_)))
                        {
                            current_font = Some(font_name.clone());
                        }
                        operands.clear();
                    }
                    "T*" => {
                        if in_text && !ctx.out.is_empty() && !ctx.out.ends_with('\n') {
                            ctx.out.push('\n');
                        }
                        operands.clear();
                    }
                    "Td" | "TD" => {
                        if in_text && operands.len() >= 2 {
                            let tx = operands[operands.len() - 2].as_f64().unwrap_or(0.0);
                            let ty = operands[operands.len() - 1].as_f64().unwrap_or(0.0);
                            if ty.abs() > 0.5 {
                                if !ctx.out.is_empty() && !ctx.out.ends_with('\n') {
                                    ctx.out.push('\n');
                                }
                            } else if tx.abs() > 0.5 && needs_space(&ctx.out) {
                                ctx.out.push(' ');
                            }
                        }
                        operands.clear();
                    }
                    "Tm" => {
                        if in_text && operands.len() >= 6 {
                            let ty = operands[operands.len() - 1].as_f64().unwrap_or(0.0);
                            if let Some(prev_y) = last_tm_y
                                && (ty - prev_y).abs() > 0.5
                                && !ctx.out.is_empty()
                                && !ctx.out.ends_with('\n')
                            {
                                ctx.out.push('\n');
                            }
                            last_tm_y = Some(ty);
                        }
                        operands.clear();
                    }
                    "Tj" => {
                        if in_text && let Some(PdfVal::Str(raw)) = operands.pop() {
                            append_decoded_text(&raw, current_font.as_deref(), fonts, ctx);
                        }
                        operands.clear();
                    }
                    "'" => {
                        if in_text {
                            if !ctx.out.is_empty() && !ctx.out.ends_with('\n') {
                                ctx.out.push('\n');
                            }
                            if let Some(PdfVal::Str(raw)) = operands.pop() {
                                append_decoded_text(&raw, current_font.as_deref(), fonts, ctx);
                            }
                        }
                        operands.clear();
                    }
                    "\"" => {
                        if in_text {
                            if !ctx.out.is_empty() && !ctx.out.ends_with('\n') {
                                ctx.out.push('\n');
                            }
                            if let Some(PdfVal::Str(raw)) = operands.pop() {
                                append_decoded_text(&raw, current_font.as_deref(), fonts, ctx);
                            }
                        }
                        operands.clear();
                    }
                    "TJ" => {
                        if in_text && let Some(PdfVal::Array(items)) = operands.pop() {
                            for item in items {
                                match item {
                                    PdfVal::Str(raw) => {
                                        append_decoded_text(
                                            &raw,
                                            current_font.as_deref(),
                                            fonts,
                                            ctx,
                                        );
                                    }
                                    PdfVal::Int(adj) if adj < -120 && needs_space(&ctx.out) => {
                                        ctx.out.push(' ');
                                    }
                                    PdfVal::Real(adj) if adj < -120.0 && needs_space(&ctx.out) => {
                                        ctx.out.push(' ');
                                    }
                                    _ => {}
                                }
                            }
                        }
                        operands.clear();
                    }
                    "BI" => {
                        // Inline image: skip until `EI` delimiter to avoid misinterpreting binary bytes.
                        skip_inline_image(&mut parser);
                        operands.clear();
                    }
                    _ => {
                        operands.clear();
                    }
                }
                continue;
            }

            if let Some(val) = parser.parse_value(0) {
                if operands.len() < 64 {
                    operands.push(val);
                }
            } else {
                parser.pos += 1;
            }
        }
    }

    fn invoke_xobject(
        &mut self,
        xobj_name: &str,
        resources: &BTreeMap<String, PdfVal>,
        parent_fonts: &BTreeMap<String, FontInfo>,
        parent_font: &Option<String>,
        form_depth: usize,
        ctx: &mut PageExtractCtx,
    ) {
        let Some(xobjs) = self.resolve_dict_entry(resources, "XObject") else {
            return;
        };
        let Some(entry) = xobjs.get(xobj_name).cloned() else {
            return;
        };
        let Some((obj_id, resolved)) = self.resolve_with_id(&entry) else {
            return;
        };
        let Some(dict) = resolved.as_dict() else {
            return;
        };
        match dict.get("Subtype").and_then(PdfVal::as_name) {
            Some("Image") => {
                ctx.has_images = true;
            }
            Some("Form") => {
                let PdfVal::Stream { dict, start, end } = resolved else {
                    return;
                };
                if let Some(id) = obj_id
                    && !ctx.active_forms.insert(id)
                {
                    ctx.had_skipped_or_unsupported_stream = true;
                    ctx.notes.push(format!(
                        "page {} skipped recursive Form XObject /{xobj_name}",
                        ctx.page_num
                    ));
                    return;
                }
                self.extract_form_xobject(
                    xobj_name,
                    &dict,
                    start,
                    end,
                    resources,
                    parent_fonts,
                    parent_font,
                    form_depth,
                    ctx,
                );
                if let Some(id) = obj_id {
                    ctx.active_forms.remove(&id);
                }
            }
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn extract_form_xobject(
        &mut self,
        xobj_name: &str,
        dict: &BTreeMap<String, PdfVal>,
        start: usize,
        end: usize,
        parent_resources: &BTreeMap<String, PdfVal>,
        parent_fonts: &BTreeMap<String, FontInfo>,
        parent_font: &Option<String>,
        form_depth: usize,
        ctx: &mut PageExtractCtx,
    ) {
        if form_depth >= MAX_FORM_DEPTH {
            ctx.had_skipped_or_unsupported_stream = true;
            ctx.notes.push(format!(
                "page {} skipped nested Form XObject /{xobj_name} beyond depth limit",
                ctx.page_num
            ));
            return;
        }
        if ctx.form_invocations >= MAX_FORMS_PER_PAGE {
            ctx.had_skipped_or_unsupported_stream = true;
            ctx.notes.push(format!(
                "page {} stopped expanding Form XObjects at limit ({MAX_FORMS_PER_PAGE})",
                ctx.page_num
            ));
            return;
        }
        if self.work >= MAX_WORK {
            ctx.had_skipped_or_unsupported_stream = true;
            ctx.notes.push("stopped early at guest work budget".into());
            return;
        }
        ctx.form_invocations += 1;

        let decoded = match self.decode_stream(dict, start, end) {
            Ok(bytes) => bytes,
            Err(StreamError::UnsupportedFilter(name)) => {
                ctx.had_skipped_or_unsupported_stream = true;
                ctx.notes.push(format!(
                    "page {} Form XObject /{xobj_name} uses unsupported stream compression/filter /{name}",
                    ctx.page_num
                ));
                return;
            }
            Err(StreamError::UnsupportedPredictor(pred)) => {
                ctx.had_skipped_or_unsupported_stream = true;
                ctx.notes.push(format!(
                    "page {} Form XObject /{xobj_name} uses unsupported FlateDecode predictor {pred}",
                    ctx.page_num
                ));
                return;
            }
            Err(StreamError::TooLarge) => {
                ctx.had_skipped_or_unsupported_stream = true;
                ctx.notes.push(format!(
                    "page {} Form XObject /{xobj_name} exceeds viewer decompression limit",
                    ctx.page_num
                ));
                return;
            }
            Err(StreamError::Corrupt(reason)) => {
                ctx.had_skipped_or_unsupported_stream = true;
                ctx.notes.push(format!(
                    "page {} Form XObject /{xobj_name} could not be decoded: {reason}",
                    ctx.page_num
                ));
                return;
            }
        };

        let added_sep = if !ctx.out.is_empty() && !ctx.out.ends_with('\n') {
            ctx.out.push('\n');
            true
        } else {
            false
        };
        let len_after_sep = ctx.out.len();

        if let Some(form_res) = self.resolve_dict_entry(dict, "Resources") {
            let (form_fonts, font_notes) = self.load_page_fonts(ctx.page_num, &form_res);
            ctx.notes.extend(font_notes);
            if self.page_has_images(&form_res) {
                ctx.has_images = true;
            }
            self.extract_content_stream(
                &decoded,
                &form_res,
                &form_fonts,
                None,
                form_depth + 1,
                ctx,
            );
        } else {
            self.extract_content_stream(
                &decoded,
                parent_resources,
                parent_fonts,
                parent_font.clone(),
                form_depth + 1,
                ctx,
            );
        }

        if added_sep && ctx.out.len() == len_after_sep {
            ctx.out.pop();
        }
    }
}

fn append_decoded_text(
    raw: &[u8],
    font_name: Option<&str>,
    fonts: &BTreeMap<String, FontInfo>,
    ctx: &mut PageExtractCtx,
) {
    if let Some(name) = font_name
        && let Some(font) = fonts.get(name)
    {
        if let Some(map) = &font.to_unicode {
            ctx.out.push_str(&map.decode(raw));
            return;
        }
        match &font.encoding {
            FontEncoding::Simple { base, differences } => {
                if decode_simple_bytes(raw, *base, differences, &mut ctx.out) {
                    ctx.used_unmapped_glyphs = true;
                }
            }
            FontEncoding::UnmappedCid => {
                ctx.used_unmapped_cid = true;
            }
            FontEncoding::Unsupported(enc) => {
                ctx.unsupported_encodings.insert(enc.clone());
            }
        }
        return;
    }

    // Fallback when a content stream references a font not present in `/Resources /Font`:
    // decode printable StandardEncoding characters rather than PDFDocEncoding metadata bytes.
    let empty_diffs = BTreeMap::new();
    if decode_simple_bytes(
        raw,
        Some(BaseEncoding::Standard),
        &empty_diffs,
        &mut ctx.out,
    ) {
        ctx.used_unmapped_glyphs = true;
    }
}

fn decode_simple_bytes(
    raw: &[u8],
    base: Option<BaseEncoding>,
    differences: &BTreeMap<u8, Option<String>>,
    out: &mut String,
) -> bool {
    let mut unmapped = false;
    for &b in raw {
        if let Some(override_val) = differences.get(&b) {
            match override_val {
                Some(text) => out.push_str(text),
                None => unmapped = true,
            }
            continue;
        }
        if let Some(base_enc) = base {
            if let Some(ch) = decode_base_encoding_byte(base_enc, b) {
                out.push(ch);
            } else if matches!(b, 0x09 | 0x0A | 0x0D) {
                out.push(char::from(b));
            } else if b >= 0x20 {
                unmapped = true;
            }
        } else if matches!(b, 0x09 | 0x0A | 0x0D) {
            out.push(char::from(b));
        } else {
            unmapped = true;
        }
    }
    unmapped
}

fn decode_base_encoding_byte(base: BaseEncoding, b: u8) -> Option<char> {
    match base {
        BaseEncoding::WinAnsi => win_ansi_char(b),
        BaseEncoding::MacRoman => mac_roman_char(b),
        BaseEncoding::Standard => standard_encoding_char(b),
        BaseEncoding::PdfDoc => match b {
            0x20..=0x7E => Some(char::from(b)),
            0x80..=0xFF => pdf_doc_encoding_char(b),
            _ => None,
        },
    }
}

/// ISO 32000-1 Annex D.2 WinAnsiEncoding (Windows-1252).
fn win_ansi_char(b: u8) -> Option<char> {
    match b {
        0x20..=0x7E => Some(char::from(b)),
        0x80 => Some('\u{20AC}'), // Euro
        0x82 => Some('\u{201A}'), // quotesinglbase
        0x83 => Some('\u{0192}'), // florin
        0x84 => Some('\u{201E}'), // quotedblbase
        0x85 => Some('\u{2026}'), // ellipsis
        0x86 => Some('\u{2020}'), // dagger
        0x87 => Some('\u{2021}'), // daggerdbl
        0x88 => Some('\u{02C6}'), // circumflex
        0x89 => Some('\u{2030}'), // perthousand
        0x8A => Some('\u{0160}'), // Scaron
        0x8B => Some('\u{2039}'), // guilsinglleft
        0x8C => Some('\u{0152}'), // OE
        0x8E => Some('\u{017D}'), // Zcaron
        0x91 => Some('\u{2018}'), // quoteleft
        0x92 => Some('\u{2019}'), // quoteright
        0x93 => Some('\u{201C}'), // quotedblleft
        0x94 => Some('\u{201D}'), // quotedblright
        0x95 => Some('\u{2022}'), // bullet
        0x96 => Some('\u{2013}'), // endash
        0x97 => Some('\u{2014}'), // emdash
        0x98 => Some('\u{02DC}'), // tilde
        0x99 => Some('\u{2122}'), // trademark
        0x9A => Some('\u{0161}'), // scaron
        0x9B => Some('\u{203A}'), // guilsinglright
        0x9C => Some('\u{0153}'), // oe
        0x9E => Some('\u{017E}'), // zcaron
        0x9F => Some('\u{0178}'), // Ydieresis
        0xA0..=0xFF => Some(char::from(b)),
        _ => None,
    }
}

/// ISO 32000-1 Annex D.2 MacRomanEncoding.
fn mac_roman_char(b: u8) -> Option<char> {
    if (0x20..=0x7E).contains(&b) {
        return Some(char::from(b));
    }
    match b {
        0x80 => Some('\u{00C4}'), // Adieresis
        0x81 => Some('\u{00C5}'), // Aring
        0x82 => Some('\u{00C7}'), // Ccedilla
        0x83 => Some('\u{00C9}'), // Eacute
        0x84 => Some('\u{00D1}'), // Ntilde
        0x85 => Some('\u{00D6}'), // Odieresis
        0x86 => Some('\u{00DC}'), // Udieresis
        0x87 => Some('\u{00E1}'), // aacute
        0x88 => Some('\u{00E0}'), // agrave
        0x89 => Some('\u{00E2}'), // acircumflex
        0x8A => Some('\u{00E4}'), // adieresis
        0x8B => Some('\u{00E3}'), // atilde
        0x8C => Some('\u{00E5}'), // aring
        0x8D => Some('\u{00E7}'), // ccedilla
        0x8E => Some('\u{00E9}'), // eacute
        0x8F => Some('\u{00E8}'), // egrave
        0x90 => Some('\u{00EA}'), // ecircumflex
        0x91 => Some('\u{00EB}'), // edieresis
        0x92 => Some('\u{00ED}'), // iacute
        0x93 => Some('\u{00EC}'), // igrave
        0x94 => Some('\u{00EE}'), // icircumflex
        0x95 => Some('\u{00EF}'), // idieresis
        0x96 => Some('\u{00F1}'), // ntilde
        0x97 => Some('\u{00F3}'), // oacute
        0x98 => Some('\u{00F2}'), // ograve
        0x99 => Some('\u{00F4}'), // ocircumflex
        0x9A => Some('\u{00F6}'), // odieresis
        0x9B => Some('\u{00F5}'), // otilde
        0x9C => Some('\u{00FA}'), // uacute
        0x9D => Some('\u{00F9}'), // ugrave
        0x9E => Some('\u{00FB}'), // ucircumflex
        0x9F => Some('\u{00FC}'), // udieresis
        0xA0 => Some('\u{2020}'), // dagger
        0xA1 => Some('\u{00B0}'), // degree
        0xA2 => Some('\u{00A2}'), // cent
        0xA3 => Some('\u{00A3}'), // sterling
        0xA4 => Some('\u{00A7}'), // section
        0xA5 => Some('\u{2022}'), // bullet
        0xA6 => Some('\u{00B6}'), // paragraph
        0xA7 => Some('\u{00DF}'), // germandbls
        0xA8 => Some('\u{00AE}'), // registered
        0xA9 => Some('\u{00A9}'), // copyright
        0xAA => Some('\u{2122}'), // trademark
        0xAB => Some('\u{00B4}'), // acute
        0xAC => Some('\u{00A8}'), // dieresis
        0xAE => Some('\u{00C6}'), // AE
        0xAF => Some('\u{00D8}'), // Oslash
        0xB1 => Some('\u{00B1}'), // plusminus
        0xB4 => Some('\u{00A5}'), // yen
        0xB5 => Some('\u{00B5}'), // mu
        0xBB => Some('\u{00AA}'), // ordfeminine
        0xBC => Some('\u{00BA}'), // ordmasculine
        0xBE => Some('\u{00E6}'), // ae
        0xBF => Some('\u{00F8}'), // oslash
        0xC0 => Some('\u{00BF}'), // questiondown
        0xC1 => Some('\u{00A1}'), // exclamdown
        0xC2 => Some('\u{00AC}'), // logicalnot
        0xC4 => Some('\u{0192}'), // florin
        0xC7 => Some('\u{00AB}'), // guillemotleft
        0xC8 => Some('\u{00BB}'), // guillemotright
        0xC9 => Some('\u{2026}'), // ellipsis
        0xCA => Some('\u{00A0}'), // nbspace
        0xCB => Some('\u{00C0}'), // Agrave
        0xCC => Some('\u{00C3}'), // Atilde
        0xCD => Some('\u{00D5}'), // Otilde
        0xCE => Some('\u{0152}'), // OE
        0xCF => Some('\u{0153}'), // oe
        0xD0 => Some('\u{2013}'), // endash
        0xD1 => Some('\u{2014}'), // emdash
        0xD2 => Some('\u{201C}'), // quotedblleft
        0xD3 => Some('\u{201D}'), // quotedblright
        0xD4 => Some('\u{2018}'), // quoteleft
        0xD5 => Some('\u{2019}'), // quoteright
        0xD6 => Some('\u{00F7}'), // divide
        0xD8 => Some('\u{00FF}'), // ydieresis
        0xD9 => Some('\u{0178}'), // Ydieresis
        0xDA => Some('\u{2044}'), // fraction
        0xDB => Some('\u{00A4}'), // currency (ISO 32000-1 Table D.2)
        0xDC => Some('\u{2039}'), // guilsinglleft
        0xDD => Some('\u{203A}'), // guilsinglright
        0xDE => Some('\u{FB01}'), // fi
        0xDF => Some('\u{FB02}'), // fl
        0xE0 => Some('\u{2021}'), // daggerdbl
        0xE1 => Some('\u{00B7}'), // periodcentered
        0xE2 => Some('\u{201A}'), // quotesinglbase
        0xE3 => Some('\u{201E}'), // quotedblbase
        0xE4 => Some('\u{2030}'), // perthousand
        0xE5 => Some('\u{00C2}'), // Acircumflex
        0xE6 => Some('\u{00CA}'), // Ecircumflex
        0xE7 => Some('\u{00C1}'), // Aacute
        0xE8 => Some('\u{00CB}'), // Edieresis
        0xE9 => Some('\u{00C8}'), // Egrave
        0xEA => Some('\u{00CD}'), // Iacute
        0xEB => Some('\u{00CE}'), // Icircumflex
        0xEC => Some('\u{00CF}'), // Idieresis
        0xED => Some('\u{00CC}'), // Igrave
        0xEE => Some('\u{00D3}'), // Oacute
        0xEF => Some('\u{00D4}'), // Ocircumflex
        0xF1 => Some('\u{00D2}'), // Ograve
        0xF2 => Some('\u{00DA}'), // Uacute
        0xF3 => Some('\u{00DB}'), // Ucircumflex
        0xF4 => Some('\u{00D9}'), // Ugrave
        0xF5 => Some('\u{0131}'), // dotlessi
        0xF6 => Some('\u{02C6}'), // circumflex
        0xF7 => Some('\u{02DC}'), // tilde
        0xF8 => Some('\u{00AF}'), // macron
        0xF9 => Some('\u{02D8}'), // breve
        0xFA => Some('\u{02D9}'), // dotaccent
        0xFB => Some('\u{02DA}'), // ring
        0xFC => Some('\u{00B8}'), // cedilla
        0xFD => Some('\u{02DD}'), // hungarumlaut
        0xFE => Some('\u{02DB}'), // ogonek
        0xFF => Some('\u{02C7}'), // caron
        _ => None,
    }
}

/// ISO 32000-1 Annex D.2 StandardEncoding.
fn standard_encoding_char(b: u8) -> Option<char> {
    match b {
        0x27 => Some('\u{2019}'), // quoteright
        0x60 => Some('\u{2018}'), // quoteleft
        0x20..=0x7E => Some(char::from(b)),
        0xA1 => Some('\u{00A1}'), // exclamdown
        0xA2 => Some('\u{00A2}'), // cent
        0xA3 => Some('\u{00A3}'), // sterling
        0xA4 => Some('\u{2044}'), // fraction
        0xA5 => Some('\u{00A5}'), // yen
        0xA6 => Some('\u{0192}'), // florin
        0xA7 => Some('\u{00A7}'), // section
        0xA8 => Some('\u{00A4}'), // currency
        0xA9 => Some('\''),       // quotesingle
        0xAA => Some('\u{201C}'), // quotedblleft
        0xAB => Some('\u{00AB}'), // guillemotleft
        0xAC => Some('\u{2039}'), // guilsinglleft
        0xAD => Some('\u{203A}'), // guilsinglright
        0xAE => Some('\u{FB01}'), // fi
        0xAF => Some('\u{FB02}'), // fl
        0xB1 => Some('\u{2013}'), // endash
        0xB2 => Some('\u{2020}'), // dagger
        0xB3 => Some('\u{2021}'), // daggerdbl
        0xB4 => Some('\u{00B7}'), // periodcentered
        0xB6 => Some('\u{00B6}'), // paragraph
        0xB7 => Some('\u{2022}'), // bullet
        0xB8 => Some('\u{201A}'), // quotesinglbase
        0xB9 => Some('\u{201E}'), // quotedblbase
        0xBA => Some('\u{201D}'), // quotedblright
        0xBB => Some('\u{00BB}'), // guillemotright
        0xBC => Some('\u{2026}'), // ellipsis
        0xBD => Some('\u{2030}'), // perthousand
        0xBF => Some('\u{00BF}'), // questiondown
        0xC1 => Some('`'),        // grave
        0xC2 => Some('\u{00B4}'), // acute
        0xC3 => Some('\u{02C6}'), // circumflex
        0xC4 => Some('\u{02DC}'), // tilde
        0xC5 => Some('\u{00AF}'), // macron
        0xC6 => Some('\u{02D8}'), // breve
        0xC7 => Some('\u{02D9}'), // dotaccent
        0xC8 => Some('\u{00A8}'), // dieresis
        0xCA => Some('\u{02DA}'), // ring
        0xCB => Some('\u{00B8}'), // cedilla
        0xCD => Some('\u{02DD}'), // hungarumlaut
        0xCE => Some('\u{02DB}'), // ogonek
        0xCF => Some('\u{02C7}'), // caron
        0xD0 => Some('\u{2014}'), // emdash
        0xE1 => Some('\u{00C6}'), // AE
        0xE3 => Some('\u{00AA}'), // ordfeminine
        0xE8 => Some('\u{0141}'), // Lslash
        0xE9 => Some('\u{00D8}'), // Oslash
        0xEA => Some('\u{0152}'), // OE
        0xEB => Some('\u{00BA}'), // ordmasculine
        0xF1 => Some('\u{00E6}'), // ae
        0xF5 => Some('\u{0131}'), // dotlessi
        0xF8 => Some('\u{0142}'), // lslash
        0xF9 => Some('\u{00F8}'), // oslash
        0xFA => Some('\u{0153}'), // oe
        0xFB => Some('\u{00DF}'), // germandbls
        _ => None,
    }
}

/// Map an Adobe Glyph List / AGLFN glyph name (used in `/Differences`) to Unicode.
fn glyph_name_to_unicode(raw_name: &str) -> Option<String> {
    if raw_name == ".notdef" {
        return Some(String::new());
    }
    // Strip AGLFN glyph variant suffix (e.g. `a.sc` -> `a`).
    let name = raw_name.split('.').next().unwrap_or(raw_name);
    if name.is_empty() {
        return None;
    }
    // Single ASCII letter (e.g. `A`..`Z`, `a`..`z`).
    if name.len() == 1 {
        let b = name.as_bytes()[0];
        if b.is_ascii_alphabetic() {
            return Some(char::from(b).to_string());
        }
    }
    // AGLFN `uniXXXX` (one or more 4-hex-digit BMP code points).
    if let Some(hex) = name.strip_prefix("uni")
        && !hex.is_empty()
        && hex.len().is_multiple_of(4)
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b))
    {
        let mut out = String::new();
        for chunk in hex.as_bytes().as_chunks::<4>().0 {
            let s = std::str::from_utf8(chunk).ok()?;
            let code = u32::from_str_radix(s, 16).ok()?;
            let ch = char::from_u32(code)?;
            out.push(ch);
        }
        return Some(out);
    }
    // AGLFN `uXXXX`..`uXXXXXX`.
    if let Some(hex) = name.strip_prefix('u')
        && (4..=6).contains(&hex.len())
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b))
    {
        let code = u32::from_str_radix(hex, 16).ok()?;
        return char::from_u32(code).map(|ch| ch.to_string());
    }

    let mapped = match name {
        "space" => " ",
        "nbspace" | "nonbreakingspace" => "\u{00A0}",
        "exclam" => "!",
        "quotedbl" => "\"",
        "numbersign" => "#",
        "dollar" => "$",
        "percent" => "%",
        "ampersand" => "&",
        "quotesingle" => "'",
        "parenleft" => "(",
        "parenright" => ")",
        "asterisk" => "*",
        "plus" => "+",
        "comma" => ",",
        "hyphen" | "sfthyphen" => "-",
        "period" => ".",
        "slash" => "/",
        "zero" => "0",
        "one" => "1",
        "two" => "2",
        "three" => "3",
        "four" => "4",
        "five" => "5",
        "six" => "6",
        "seven" => "7",
        "eight" => "8",
        "nine" => "9",
        "colon" => ":",
        "semicolon" => ";",
        "less" => "<",
        "equal" => "=",
        "greater" => ">",
        "question" => "?",
        "at" => "@",
        "bracketleft" => "[",
        "backslash" => "\\",
        "bracketright" => "]",
        "asciicircum" => "^",
        "underscore" => "_",
        "grave" => "`",
        "braceleft" => "{",
        "bar" => "|",
        "braceright" => "}",
        "asciitilde" => "~",
        "Euro" => "\u{20AC}",
        "bullet" => "\u{2022}",
        "dagger" => "\u{2020}",
        "daggerdbl" => "\u{2021}",
        "ellipsis" => "\u{2026}",
        "emdash" => "\u{2014}",
        "endash" => "\u{2013}",
        "florin" => "\u{0192}",
        "fraction" => "\u{2044}",
        "guilsinglleft" => "\u{2039}",
        "guilsinglright" => "\u{203A}",
        "guillemotleft" => "\u{00AB}",
        "guillemotright" => "\u{00BB}",
        "minus" => "\u{2212}",
        "perthousand" => "\u{2030}",
        "quotedblbase" => "\u{201E}",
        "quotedblleft" => "\u{201C}",
        "quotedblright" => "\u{201D}",
        "quoteleft" => "\u{2018}",
        "quoteright" => "\u{2019}",
        "quotesinglbase" => "\u{201A}",
        "trademark" => "\u{2122}",
        "fi" => "\u{FB01}",
        "fl" => "\u{FB02}",
        "ff" => "\u{FB00}",
        "ffi" => "\u{FB03}",
        "ffl" => "\u{FB04}",
        "Lslash" => "\u{0141}",
        "lslash" => "\u{0142}",
        "OE" => "\u{0152}",
        "oe" => "\u{0153}",
        "Scaron" => "\u{0160}",
        "scaron" => "\u{0161}",
        "Ydieresis" => "\u{0178}",
        "Zcaron" => "\u{017D}",
        "zcaron" => "\u{017E}",
        "dotlessi" => "\u{0131}",
        "exclamdown" => "\u{00A1}",
        "cent" => "\u{00A2}",
        "sterling" => "\u{00A3}",
        "currency" => "\u{00A4}",
        "yen" => "\u{00A5}",
        "brokenbar" => "\u{00A6}",
        "section" => "\u{00A7}",
        "dieresis" => "\u{00A8}",
        "copyright" => "\u{00A9}",
        "ordfeminine" => "\u{00AA}",
        "logicalnot" => "\u{00AC}",
        "registered" => "\u{00AE}",
        "macron" => "\u{00AF}",
        "degree" => "\u{00B0}",
        "plusminus" => "\u{00B1}",
        "twosuperior" => "\u{00B2}",
        "threesuperior" => "\u{00B3}",
        "acute" => "\u{00B4}",
        "mu" => "\u{00B5}",
        "paragraph" => "\u{00B6}",
        "periodcentered" => "\u{00B7}",
        "cedilla" => "\u{00B8}",
        "onesuperior" => "\u{00B9}",
        "ordmasculine" => "\u{00BA}",
        "onequarter" => "\u{00BC}",
        "onehalf" => "\u{00BD}",
        "threequarters" => "\u{00BE}",
        "questiondown" => "\u{00BF}",
        "Agrave" => "\u{00C0}",
        "Aacute" => "\u{00C1}",
        "Acircumflex" => "\u{00C2}",
        "Atilde" => "\u{00C3}",
        "Adieresis" => "\u{00C4}",
        "Aring" => "\u{00C5}",
        "AE" => "\u{00C6}",
        "Ccedilla" => "\u{00C7}",
        "Egrave" => "\u{00C8}",
        "Eacute" => "\u{00C9}",
        "Ecircumflex" => "\u{00CA}",
        "Edieresis" => "\u{00CB}",
        "Igrave" => "\u{00CC}",
        "Iacute" => "\u{00CD}",
        "Icircumflex" => "\u{00CE}",
        "Idieresis" => "\u{00CF}",
        "Eth" => "\u{00D0}",
        "Ntilde" => "\u{00D1}",
        "Ograve" => "\u{00D2}",
        "Oacute" => "\u{00D3}",
        "Ocircumflex" => "\u{00D4}",
        "Otilde" => "\u{00D5}",
        "Odieresis" => "\u{00D6}",
        "multiply" => "\u{00D7}",
        "Oslash" => "\u{00D8}",
        "Ugrave" => "\u{00D9}",
        "Uacute" => "\u{00DA}",
        "Ucircumflex" => "\u{00DB}",
        "Udieresis" => "\u{00DC}",
        "Yacute" => "\u{00DD}",
        "Thorn" => "\u{00DE}",
        "germandbls" => "\u{00DF}",
        "agrave" => "\u{00E0}",
        "aacute" => "\u{00E1}",
        "acircumflex" => "\u{00E2}",
        "atilde" => "\u{00E3}",
        "adieresis" => "\u{00E4}",
        "aring" => "\u{00E5}",
        "ae" => "\u{00E6}",
        "ccedilla" => "\u{00E7}",
        "egrave" => "\u{00E8}",
        "eacute" => "\u{00E9}",
        "ecircumflex" => "\u{00EA}",
        "edieresis" => "\u{00EB}",
        "igrave" => "\u{00EC}",
        "iacute" => "\u{00ED}",
        "icircumflex" => "\u{00EE}",
        "idieresis" => "\u{00EF}",
        "eth" => "\u{00F0}",
        "ntilde" => "\u{00F1}",
        "ograve" => "\u{00F2}",
        "oacute" => "\u{00F3}",
        "ocircumflex" => "\u{00F4}",
        "otilde" => "\u{00F5}",
        "odieresis" => "\u{00F6}",
        "divide" => "\u{00F7}",
        "oslash" => "\u{00F8}",
        "ugrave" => "\u{00F9}",
        "uacute" => "\u{00FA}",
        "ucircumflex" => "\u{00FB}",
        "udieresis" => "\u{00FC}",
        "yacute" => "\u{00FD}",
        "thorn" => "\u{00FE}",
        "ydieresis" => "\u{00FF}",
        "circumflex" => "\u{02C6}",
        "caron" => "\u{02C7}",
        "breve" => "\u{02D8}",
        "dotaccent" => "\u{02D9}",
        "ring" => "\u{02DA}",
        "ogonek" => "\u{02DB}",
        "tilde" => "\u{02DC}",
        "hungarumlaut" => "\u{02DD}",
        _ => return None,
    };
    Some(mapped.to_string())
}

fn needs_space(out: &str) -> bool {
    out.chars().last().is_some_and(|c| !c.is_whitespace())
}

fn normalize_extracted_text(raw: &str) -> String {
    let lines: Vec<&str> = raw.lines().map(str::trim_end).collect();
    let joined = lines.join("\n");
    joined.trim().to_string()
}

fn skip_inline_image(parser: &mut Parser<'_>) {
    // Skip inline image dictionary (`ID`) and binary data until whitespace + `EI` + delimiter/ws.
    if let Some(id_offset) = find_subslice(&parser.bytes[parser.pos..], b"ID") {
        parser.pos += id_offset + 2;
    }
    while parser.pos + 2 <= parser.bytes.len() {
        if parser.bytes[parser.pos..].starts_with(b"EI")
            && (parser.pos == 0 || is_ws(parser.bytes[parser.pos - 1]))
            && is_keyword_boundary(parser.bytes, parser.pos + 2)
        {
            parser.pos += 2;
            return;
        }
        parser.pos += 1;
    }
}

fn is_operator_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || matches!(b, b'\'' | b'"' | b'*')
}

/// Decode a PDF metadata text string (UTF-16BE with BOM, UTF-8 with BOM, or PDFDocEncoding).
fn decode_pdf_text_string(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return decode_utf16be_raw(&bytes[2..]);
    }
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        match b {
            0x09 | 0x0A | 0x0D => out.push(char::from(b)),
            0x20..=0x7E => out.push(char::from(b)),
            0x80..=0xFF => {
                if let Some(ch) = pdf_doc_encoding_char(b) {
                    out.push(ch);
                }
            }
            _ => {}
        }
    }
    out
}

fn pdf_doc_encoding_char(b: u8) -> Option<char> {
    match b {
        0x80 => Some('\u{2022}'), // bullet
        0x81 => Some('\u{2020}'), // dagger
        0x82 => Some('\u{2021}'), // double dagger
        0x83 => Some('\u{2026}'), // ellipsis
        0x84 => Some('\u{2014}'), // em dash
        0x85 => Some('\u{2013}'), // en dash
        0x86 => Some('\u{0192}'),
        0x87 => Some('\u{2044}'),
        0x88 => Some('\u{2039}'),
        0x89 => Some('\u{203A}'),
        0x8A => Some('\u{2212}'),
        0x8B => Some('\u{2030}'),
        0x8C => Some('\u{201E}'),
        0x8D => Some('\u{201C}'),
        0x8E => Some('\u{201D}'),
        0x8F => Some('\u{2018}'),
        0x90 => Some('\u{2019}'),
        0x91 => Some('\u{201A}'),
        0x92 => Some('\u{2122}'),
        0x93 => Some('\u{FB01}'),
        0x94 => Some('\u{FB02}'),
        0x95 => Some('\u{0141}'),
        0x96 => Some('\u{0152}'),
        0x97 => Some('\u{0160}'),
        0x98 => Some('\u{0178}'),
        0x99 => Some('\u{017D}'),
        0x9A => Some('\u{0131}'),
        0x9B => Some('\u{0142}'),
        0x9C => Some('\u{0153}'),
        0x9D => Some('\u{0161}'),
        0x9E => Some('\u{017E}'),
        0x9F => None,
        0xA0 => Some('\u{20AC}'),
        other => Some(char::from(other)),
    }
}

/// Minimal recursive-descent PDF object parser.
struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(bytes: &'a [u8], pos: usize) -> Self {
        Self { bytes, pos }
    }

    fn skip_ws(&mut self) {
        self.pos = skip_ws_and_comments(self.bytes, self.pos);
    }

    fn read_keyword(&mut self) -> String {
        let start = self.pos;
        if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'\'' | b'"') {
            self.pos += 1;
            return char::from(self.bytes[start]).to_string();
        }
        while self.pos < self.bytes.len()
            && !is_ws(self.bytes[self.pos])
            && !is_delim(self.bytes[self.pos])
        {
            self.pos += 1;
        }
        String::from_utf8_lossy(&self.bytes[start..self.pos]).into_owned()
    }

    fn parse_value(&mut self, depth: usize) -> Option<PdfVal> {
        if depth > MAX_PARSE_DEPTH {
            return None;
        }
        self.skip_ws();
        let &b = self.bytes.get(self.pos)?;
        match b {
            b'(' => self.parse_literal_string(),
            b'<' if self.bytes.get(self.pos + 1) == Some(&b'<') => self.parse_dict_or_stream(depth),
            b'<' => self.parse_hex_string(),
            b'[' => self.parse_array(depth),
            b'/' => self.parse_name(),
            b'+' | b'-' | b'.' | b'0'..=b'9' => self.parse_number_or_ref(),
            _ => {
                let saved = self.pos;
                let word = self.read_keyword();
                match word.as_str() {
                    "true" => Some(PdfVal::Bool(true)),
                    "false" => Some(PdfVal::Bool(false)),
                    "null" => Some(PdfVal::Null),
                    _ => {
                        self.pos = saved;
                        None
                    }
                }
            }
        }
    }

    fn parse_literal_string(&mut self) -> Option<PdfVal> {
        if self.bytes.get(self.pos) != Some(&b'(') {
            return None;
        }
        self.pos += 1;
        let mut out = Vec::new();
        let mut parens = 1usize;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            match b {
                b'\\' => {
                    let &next = self.bytes.get(self.pos)?;
                    self.pos += 1;
                    match next {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0C),
                        b'(' => out.push(b'('),
                        b')' => out.push(b')'),
                        b'\\' => out.push(b'\\'),
                        b'\r' => {
                            if self.bytes.get(self.pos) == Some(&b'\n') {
                                self.pos += 1;
                            }
                        }
                        b'\n' => {}
                        b'0'..=b'7' => {
                            let mut val = u32::from(next - b'0');
                            for _ in 0..2 {
                                if let Some(&d) = self.bytes.get(self.pos)
                                    && (b'0'..=b'7').contains(&d)
                                {
                                    val = val * 8 + u32::from(d - b'0');
                                    self.pos += 1;
                                } else {
                                    break;
                                }
                            }
                            out.push((val & 0xFF) as u8);
                        }
                        other => out.push(other),
                    }
                }
                b'(' => {
                    parens += 1;
                    out.push(b'(');
                }
                b')' => {
                    parens -= 1;
                    if parens == 0 {
                        return Some(PdfVal::Str(out));
                    }
                    out.push(b')');
                }
                other => out.push(other),
            }
        }
        Some(PdfVal::Str(out))
    }

    fn parse_hex_string(&mut self) -> Option<PdfVal> {
        if self.bytes.get(self.pos) != Some(&b'<') {
            return None;
        }
        self.pos += 1;
        let mut out = Vec::new();
        let mut high: Option<u8> = None;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            if b == b'>' {
                if let Some(hi) = high {
                    out.push(hi << 4);
                }
                return Some(PdfVal::Str(out));
            }
            if let Some(nib) = hex_nibble(b) {
                if let Some(hi) = high.take() {
                    out.push((hi << 4) | nib);
                } else {
                    high = Some(nib);
                }
            }
        }
        Some(PdfVal::Str(out))
    }

    fn parse_name(&mut self) -> Option<PdfVal> {
        if self.bytes.get(self.pos) != Some(&b'/') {
            return None;
        }
        self.pos += 1;
        let mut out = Vec::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if is_ws(b) || is_delim(b) {
                break;
            }
            if b == b'#'
                && self.pos + 2 < self.bytes.len()
                && let (Some(h), Some(l)) = (
                    hex_nibble(self.bytes[self.pos + 1]),
                    hex_nibble(self.bytes[self.pos + 2]),
                )
            {
                out.push((h << 4) | l);
                self.pos += 3;
                continue;
            }
            out.push(b);
            self.pos += 1;
        }
        Some(PdfVal::Name(String::from_utf8_lossy(&out).into_owned()))
    }

    fn parse_array(&mut self, depth: usize) -> Option<PdfVal> {
        if self.bytes.get(self.pos) != Some(&b'[') {
            return None;
        }
        self.pos += 1;
        let mut items = Vec::new();
        while self.pos < self.bytes.len() && items.len() < MAX_COLLECTION_ITEMS {
            self.skip_ws();
            if self.bytes.get(self.pos) == Some(&b']') {
                self.pos += 1;
                return Some(PdfVal::Array(items));
            }
            if let Some(val) = self.parse_value(depth + 1) {
                items.push(val);
            } else {
                break;
            }
        }
        Some(PdfVal::Array(items))
    }

    fn parse_dict_or_stream(&mut self, depth: usize) -> Option<PdfVal> {
        if !self.bytes[self.pos..].starts_with(b"<<") {
            return None;
        }
        self.pos += 2;
        let mut dict = BTreeMap::new();
        while self.pos < self.bytes.len() && dict.len() < MAX_COLLECTION_ITEMS {
            self.skip_ws();
            if self.bytes[self.pos..].starts_with(b">>") {
                self.pos += 2;
                break;
            }
            let Some(PdfVal::Name(key)) = self.parse_name() else {
                break;
            };
            let Some(val) = self.parse_value(depth + 1) else {
                break;
            };
            dict.insert(key, val);
        }

        // Check for a `stream` immediately following a top-level dictionary.
        if depth == 0 {
            let saved = self.pos;
            self.skip_ws();
            if self.bytes[self.pos..].starts_with(b"stream")
                && is_stream_eol(self.bytes, self.pos + 6)
            {
                let mut start = self.pos + 6;
                if self.bytes.get(start) == Some(&b'\r')
                    && self.bytes.get(start + 1) == Some(&b'\n')
                {
                    start += 2;
                } else if self.bytes.get(start) == Some(&b'\n') {
                    start += 1;
                }
                let end = find_stream_end(self.bytes, start, &dict);
                self.pos = end;
                return Some(PdfVal::Stream { dict, start, end });
            }
            self.pos = saved;
        }

        Some(PdfVal::Dict(dict))
    }

    fn parse_number_or_ref(&mut self) -> Option<PdfVal> {
        let start = self.pos;
        if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
            self.pos += 1;
        }
        let mut has_dot = false;
        let mut digits = 0usize;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_digit() {
                digits += 1;
                self.pos += 1;
            } else if b == b'.' && !has_dot {
                has_dot = true;
                self.pos += 1;
            } else {
                break;
            }
        }
        if digits == 0 {
            self.pos = start;
            return None;
        }
        let slice = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
        if has_dot {
            let f: f64 = slice.parse().ok()?;
            return Some(PdfVal::Real(f));
        }
        let num: i64 = slice.parse().ok()?;
        // Check for indirect reference `N G R`.
        if let Ok(obj_num) = u32::try_from(num) {
            let saved = self.pos;
            self.skip_ws();
            let gen_start = self.pos;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
            if self.pos > gen_start
                && std::str::from_utf8(&self.bytes[gen_start..self.pos])
                    .unwrap_or("")
                    .parse::<u16>()
                    .is_ok()
            {
                self.skip_ws();
                if self.bytes.get(self.pos) == Some(&b'R')
                    && is_keyword_boundary(self.bytes, self.pos + 1)
                {
                    self.pos += 1;
                    return Some(PdfVal::Ref(obj_num));
                }
            }
            self.pos = saved;
        }
        Some(PdfVal::Int(num))
    }
}

fn find_stream_end(bytes: &[u8], start: usize, dict: &BTreeMap<String, PdfVal>) -> usize {
    if let Some(len) = dict
        .get("Length")
        .and_then(PdfVal::as_i64)
        .and_then(|n| usize::try_from(n).ok())
        && let Some(candidate) = start.checked_add(len)
        && candidate <= bytes.len()
    {
        let after = skip_ws_and_comments(bytes, candidate);
        if bytes[after..].starts_with(b"endstream") {
            return candidate;
        }
    }
    if let Some(offset) = find_subslice(&bytes[start..], b"endstream") {
        let mut end = start + offset;
        if end >= start + 2 && &bytes[end - 2..end] == b"\r\n" {
            end -= 2;
        } else if end > start && matches!(bytes[end - 1], b'\n' | b'\r') {
            end -= 1;
        }
        return end;
    }
    bytes.len()
}

fn match_obj_header(bytes: &[u8], pos: usize) -> Option<(u32, usize)> {
    let mut i = pos;
    let num_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == num_start || i - num_start > 10 {
        return None;
    }
    let obj_num: u32 = std::str::from_utf8(&bytes[num_start..i])
        .ok()?
        .parse()
        .ok()?;
    if i >= bytes.len() || !is_ws(bytes[i]) {
        return None;
    }
    i = skip_ws_and_comments(bytes, i);
    let gen_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == gen_start || i - gen_start > 5 {
        return None;
    }
    if i >= bytes.len() || !is_ws(bytes[i]) {
        return None;
    }
    i = skip_ws_and_comments(bytes, i);
    if bytes[i..].starts_with(b"obj") && is_keyword_boundary(bytes, i + 3) {
        Some((obj_num, i + 3))
    } else {
        None
    }
}

/// Find the byte offset of `endobj` for an object starting at `body_start`,
/// skipping any `stream ... endstream` payloads so binary bytes cannot match `endobj`.
fn find_obj_end(bytes: &[u8], body_start: usize) -> usize {
    let mut i = body_start;
    while i < bytes.len() {
        if bytes[i] == b'(' {
            let mut p = Parser::new(bytes, i);
            let _ = p.parse_literal_string();
            i = p.pos;
            continue;
        }
        if bytes[i..].starts_with(b"stream")
            && (i == body_start || is_ws(bytes[i - 1]) || bytes[i - 1] == b'>')
            && is_stream_eol(bytes, i + 6)
        {
            let mut start = i + 6;
            if bytes.get(start) == Some(&b'\r') && bytes.get(start + 1) == Some(&b'\n') {
                start += 2;
            } else if bytes.get(start) == Some(&b'\n') {
                start += 1;
            }
            if let Some(off) = find_subslice(&bytes[start..], b"endstream") {
                i = start + off + b"endstream".len();
                continue;
            }
            return bytes.len();
        }
        if bytes[i..].starts_with(b"endobj")
            && (i == body_start || is_ws(bytes[i - 1]) || is_delim(bytes[i - 1]))
            && is_keyword_boundary(bytes, i + 6)
        {
            return i;
        }
        i += 1;
    }
    bytes.len()
}

fn is_stream_eol(bytes: &[u8], pos: usize) -> bool {
    matches!(bytes.get(pos), Some(b'\n'))
        || (bytes.get(pos) == Some(&b'\r') && bytes.get(pos + 1) == Some(&b'\n'))
}

fn skip_ws_and_comments(bytes: &[u8], mut pos: usize) -> usize {
    while pos < bytes.len() {
        if is_ws(bytes[pos]) {
            pos += 1;
        } else if bytes[pos] == b'%' {
            pos += 1;
            while pos < bytes.len() && bytes[pos] != b'\n' && bytes[pos] != b'\r' {
                pos += 1;
            }
        } else {
            break;
        }
    }
    pos
}

fn advance_to_next_line(bytes: &[u8], mut pos: usize) -> usize {
    while pos < bytes.len() && bytes[pos] != b'\n' && bytes[pos] != b'\r' {
        pos += 1;
    }
    while pos < bytes.len() && (bytes[pos] == b'\n' || bytes[pos] == b'\r') {
        pos += 1;
    }
    pos
}

fn is_ws(b: u8) -> bool {
    matches!(b, 0x00 | 0x09 | 0x0A | 0x0C | 0x0D | 0x20)
}

fn is_delim(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

fn is_keyword_boundary(bytes: &[u8], pos: usize) -> bool {
    bytes.get(pos).is_none_or(|&b| is_ws(b) || is_delim(b))
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn dedup_preserve_order(items: &mut Vec<String>) {
    let mut seen = BTreeSet::new();
    items.retain(|item| seen.insert(item.clone()));
}
