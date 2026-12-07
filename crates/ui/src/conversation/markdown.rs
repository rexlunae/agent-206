//! Markdown in message bodies, drawn as Dioxus elements and fc-dioxus
//! components inside the message's prose.
//!
//! Nothing is ever written as HTML: raw HTML in a message shows as its text,
//! only `http`, `https` and `mailto` targets become links, and images are not
//! fetched (a model could point one at any address); they show as a link with
//! their description.
use fc_dioxus::prelude::*;
use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

/// A message's Markdown. Its blocks are children of the surrounding prose,
/// so the prose's spacing between blocks applies to them.
#[component]
pub(crate) fn Markdown(source: String) -> Element {
    let nodes = parse(&source);
    children(&nodes, false)
}

/// What the parser read, as a tree.
#[derive(Debug, Clone, PartialEq)]
enum Node {
    Text(String),
    /// Inline code.
    Code(String),
    Break,
    Rule,
    /// A task list item's box.
    Task(bool),
    CodeBlock {
        lang: Option<String>,
        text: String,
    },
    Element {
        kind: Kind,
        children: Vec<Node>,
    },
}

#[derive(Debug, Clone, PartialEq)]
enum Kind {
    Paragraph,
    Heading(HeadingLevel),
    Quote,
    /// Its first number when ordered.
    List(Option<u64>),
    Item,
    Emphasis,
    Strong,
    Strike,
    /// The target when it is safe to follow.
    Link(Option<String>),
    /// An image, never loaded: the target when it is safe to follow.
    Image(Option<String>),
    /// Right-aligned columns read as numbers.
    Table(Vec<bool>),
    TableHead,
    TableRow,
    TableCell,
    /// Anything else (footnote definitions, HTML blocks): its children alone.
    Plain,
}

fn parse(source: &str) -> Vec<Node> {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut root = Vec::new();
    let mut open: Vec<(Kind, Vec<Node>)> = Vec::new();
    // A code block's text arrives as text events until its end.
    let mut code: Option<(Option<String>, String)> = None;
    for event in Parser::new_ext(source, options) {
        let leaf = match event {
            Event::Start(Tag::CodeBlock(kind)) => {
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => info
                        .split(|c: char| c.is_whitespace() || c == ',' || c == '{')
                        .next()
                        .filter(|lang| !lang.is_empty())
                        .map(str::to_owned),
                    CodeBlockKind::Indented => None,
                };
                code = Some((lang, String::new()));
                continue;
            }
            Event::End(TagEnd::CodeBlock) => match code.take() {
                Some((lang, mut text)) => {
                    // The block's last line ends with a newline the source shows as the fence.
                    if text.ends_with('\n') {
                        text.pop();
                    }
                    Node::CodeBlock { lang, text }
                }
                None => continue,
            },
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) if code.is_some() => {
                if let Some((_, block)) = code.as_mut() {
                    block.push_str(&text);
                }
                continue;
            }
            Event::Start(tag) => {
                open.push((kind(tag), Vec::new()));
                continue;
            }
            Event::End(_) => match open.pop() {
                Some((kind, children)) => Node::Element { kind, children },
                None => continue,
            },
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => {
                Node::Text(text.into_string())
            }
            Event::Code(text) | Event::InlineMath(text) | Event::DisplayMath(text) => {
                Node::Code(text.into_string())
            }
            Event::FootnoteReference(label) => Node::Text(format!("[^{label}]")),
            Event::SoftBreak | Event::HardBreak => Node::Break,
            Event::Rule => Node::Rule,
            Event::TaskListMarker(done) => Node::Task(done),
        };
        match open.last_mut() {
            Some((_, children)) => children.push(leaf),
            None => root.push(leaf),
        }
    }
    // A message still streaming can end inside a code block.
    if let Some((lang, text)) = code {
        let leaf = Node::CodeBlock { lang, text };
        match open.last_mut() {
            Some((_, children)) => children.push(leaf),
            None => root.push(leaf),
        }
    }
    while let Some((kind, children)) = open.pop() {
        let leaf = Node::Element { kind, children };
        match open.last_mut() {
            Some((_, parent)) => parent.push(leaf),
            None => root.push(leaf),
        }
    }
    root
}

fn kind(tag: Tag<'_>) -> Kind {
    match tag {
        Tag::Paragraph => Kind::Paragraph,
        Tag::Heading { level, .. } => Kind::Heading(level),
        Tag::BlockQuote(_) => Kind::Quote,
        Tag::List(start) => Kind::List(start),
        Tag::Item => Kind::Item,
        Tag::Emphasis => Kind::Emphasis,
        Tag::Strong => Kind::Strong,
        Tag::Strikethrough => Kind::Strike,
        Tag::Link { dest_url, .. } => Kind::Link(followable(&dest_url)),
        Tag::Image { dest_url, .. } => Kind::Image(followable(&dest_url)),
        Tag::Table(alignments) => Kind::Table(
            alignments
                .iter()
                .map(|alignment| *alignment == Alignment::Right)
                .collect(),
        ),
        Tag::TableHead => Kind::TableHead,
        Tag::TableRow => Kind::TableRow,
        Tag::TableCell => Kind::TableCell,
        _ => Kind::Plain,
    }
}

/// `target` when following it opens a page or a mail: never script,
/// files or an application's own routes.
pub(crate) fn followable(target: &str) -> Option<String> {
    let scheme = target.split_once(':')?.0.to_ascii_lowercase();
    matches!(scheme.as_str(), "http" | "https" | "mailto").then(|| target.to_owned())
}

/// `in_link` while an ancestor is a link, so nothing inside makes a second one.
fn node(node: &Node, in_link: bool) -> Element {
    match node {
        Node::Text(text) => rsx! { "{text}" },
        Node::Code(text) => rsx! { code { "{text}" } },
        Node::Break => rsx! { br {} },
        Node::Rule => rsx! { hr {} },
        Node::Task(done) => {
            let (glyph, said) = if *done {
                ("☑", "Done")
            } else {
                ("☐", "Not done")
            };
            rsx! { span { role: "img", aria_label: said, "{glyph} " } }
        }
        Node::CodeBlock { lang, text } => code_block(lang.as_deref(), text),
        Node::Element { kind, children } => element(kind, children, in_link),
    }
}

fn children(nodes: &[Node], in_link: bool) -> Element {
    rsx! { {nodes.iter().map(|child| node(child, in_link))} }
}

fn element(kind: &Kind, nodes: &[Node], in_link: bool) -> Element {
    let inner = children(nodes, in_link || matches!(kind, Kind::Link(Some(_))));
    match kind {
        Kind::Paragraph => rsx! { p { {inner} } },
        // A message sits under the page's and the conversation's headings.
        Kind::Heading(HeadingLevel::H1) => rsx! { h3 { {inner} } },
        Kind::Heading(HeadingLevel::H2) => rsx! { h4 { {inner} } },
        Kind::Heading(HeadingLevel::H3) => rsx! { h5 { {inner} } },
        Kind::Heading(_) => rsx! { h6 { {inner} } },
        Kind::Quote => rsx! { blockquote { {inner} } },
        Kind::List(None) => rsx! { ul { {inner} } },
        Kind::List(Some(start)) => rsx! { ol { start: "{start}", {inner} } },
        Kind::Item => rsx! { li { {inner} } },
        Kind::Emphasis => rsx! { em { {inner} } },
        Kind::Strong => rsx! { strong { {inner} } },
        Kind::Strike => rsx! { del { {inner} } },
        Kind::Link(Some(href)) => rsx! {
            a { href: "{href}", target: "_blank", rel: "noopener noreferrer", {inner} }
        },
        // An image inside a link is that link's label: the outer target stays.
        Kind::Image(Some(href)) if !in_link => rsx! {
            a { href: "{href}", target: "_blank", rel: "noopener noreferrer", "Image: " {inner} }
        },
        Kind::Image(_) => rsx! { span { "Image: " {inner} } },
        Kind::Table(numeric) => table(numeric, nodes),
        Kind::Link(None) | Kind::TableHead | Kind::TableRow | Kind::TableCell | Kind::Plain => {
            inner
        }
    }
}

pub(crate) fn code_block(lang: Option<&str>, text: &str) -> Element {
    let source = match lang {
        Some(lang) => CodeSource::highlighted(text, lang),
        None => CodeSource::Plain(text.to_owned()),
    };
    let unsupported = lang.is_some_and(|lang| !CodeSource::supports(lang));
    let label = lang
        .and_then(|lang| AccessibleName::try_from(format!("{lang} code")).ok())
        .unwrap_or_else(|| AccessibleName::from_checked_literal("Code"));
    rsx! {
        CodeBlock { source, lang: lang.map(str::to_owned), unsupported, layout: CodeLayout::Scroll(label) }
    }
}

/// A Markdown table: its head row names the columns.
fn table(numeric: &[bool], nodes: &[Node]) -> Element {
    let mut head = Vec::new();
    let mut rows = Vec::new();
    for node in nodes {
        if let Node::Element { kind, children } = node {
            let cells: Vec<&[Node]> = children
                .iter()
                .filter_map(|cell| match cell {
                    Node::Element {
                        kind: Kind::TableCell,
                        children,
                    } => Some(children.as_slice()),
                    _ => None,
                })
                .collect();
            match kind {
                Kind::TableHead => head = cells,
                _ => rows.push(cells),
            }
        }
    }
    let columns: Vec<TableColumn> = head
        .iter()
        .enumerate()
        .map(|(index, cell)| {
            let column = TableColumn::new(plain_text(cell));
            if numeric.get(index).copied().unwrap_or(false) {
                column.numeric()
            } else {
                column
            }
        })
        .collect();
    let caption = match columns.len() {
        0 => "Table".to_owned(),
        _ => format!(
            "Table of {}",
            columns
                .iter()
                .map(|column| column.header.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    let rows: Vec<TableRow> = rows
        .into_iter()
        .enumerate()
        .map(|(index, cells)| TableRow {
            key: index.to_string(),
            cells: cells
                .into_iter()
                .map(|cell| TableCell::rich(plain_text(cell), children(cell, false)))
                .collect(),
            selected: false,
        })
        .collect();
    rsx! {
        Table { caption: rsx! { "{caption}" }, caption_hidden: true, columns, rows,
            mode: SortMode::Manual, compact: true }
    }
}

/// The text a reader sees in `nodes`, without its formatting.
fn plain_text(nodes: &[Node]) -> String {
    let mut out = String::new();
    for node in nodes {
        match node {
            Node::Text(text) | Node::Code(text) => out.push_str(text),
            Node::CodeBlock { text, .. } => out.push_str(text),
            Node::Break => out.push(' '),
            Node::Rule | Node::Task(_) => {}
            Node::Element { children, .. } => out.push_str(&plain_text(children)),
        }
    }
    out
}

#[cfg(test)]
mod tests;
