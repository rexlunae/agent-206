//! Declarative `"overview"` panel scanning the workspace for supported
//! documents (`.ipynb`, `.csv`, `.tsv`, `.pdf`) using bounded `HostRequest::Find` calls.
#![forbid(unsafe_code)]

use crate::{error::ViewerError, host::Host};
use a206_extension_sdk::{EntryKind, Field, Node, Tone, UiEvent, View};

/// Element ID of the panel's refresh button.
pub const REFRESH_BUTTON: &str = "refresh";
/// Maximum files fetched per document format to keep the panel bounded.
pub const MAX_PER_KIND: u32 = 50;

struct Category {
    title: &'static str,
    field_label: &'static str,
    glob: &'static str,
}

/// Case-insensitive extension globs passed to `HostRequest::Find`.
pub const NOTEBOOK_GLOB: &str = "*.[iI][pP][yY][nN][bB]";
pub const CSV_GLOB: &str = "*.[cC][sS][vV]";
pub const TSV_GLOB: &str = "*.[tT][sS][vV]";
pub const PDF_GLOB: &str = "*.[pP][dD][fF]";

const CATEGORIES: &[Category] = &[
    Category {
        title: "Notebooks (.ipynb)",
        field_label: "Notebooks",
        glob: NOTEBOOK_GLOB,
    },
    Category {
        title: "CSV tables (.csv)",
        field_label: "CSV tables",
        glob: CSV_GLOB,
    },
    Category {
        title: "TSV tables (.tsv)",
        field_label: "TSV tables",
        glob: TSV_GLOB,
    },
    Category {
        title: "PDF documents (.pdf)",
        field_label: "PDF documents",
        glob: PDF_GLOB,
    },
];

/// Render the `"overview"` panel for the workspace.
pub fn overview(host: &mut impl Host, event: Option<&UiEvent>) -> Result<View, ViewerError> {
    // A refresh click (or initial load) performs a fresh bounded workspace scan.
    let refreshed = event.is_some_and(|e| e.element == REFRESH_BUTTON);

    let mut groups: Vec<(&Category, Vec<String>, bool)> = Vec::with_capacity(CATEGORIES.len());
    let mut total = 0usize;
    let mut any_truncated = false;

    for category in CATEGORIES {
        let found = host.find(".", category.glob, MAX_PER_KIND)?;
        let items: Vec<String> = found
            .entries
            .into_iter()
            .filter(|entry| entry.kind == EntryKind::File)
            .map(|entry| entry.path)
            .collect();
        total += items.len();
        any_truncated |= found.truncated;
        groups.push((category, items, found.truncated));
    }

    let badge = if total == 0 {
        Node::Badge {
            text: "No supported documents found".into(),
            tone: Tone::Neutral,
        }
    } else if any_truncated {
        Node::Badge {
            text: format!("{total}+ documents found (per-type cap: {MAX_PER_KIND})"),
            tone: Tone::Warning,
        }
    } else if refreshed {
        Node::Badge {
            text: format!("Refreshed: {total} document(s)"),
            tone: Tone::Success,
        }
    } else {
        Node::Badge {
            text: format!("{total} document(s) found"),
            tone: Tone::Accent,
        }
    };

    let rows: Vec<Field> = groups
        .iter()
        .map(|(category, items, truncated)| Field {
            label: category.field_label.into(),
            value: if *truncated {
                format!("{}+", items.len())
            } else {
                items.len().to_string()
            },
        })
        .collect();

    let mut nodes = vec![
        Node::Heading {
            text: "Workspace documents".into(),
        },
        badge,
        Node::Fields { rows },
        Node::Button {
            id: REFRESH_BUTTON.into(),
            label: "Refresh".into(),
        },
    ];

    if total == 0 {
        nodes.push(Node::Text {
            text: "No .ipynb, .csv, .tsv, or .pdf files were found in this workspace.".into(),
        });
    } else {
        for (category, items, truncated) in groups {
            if items.is_empty() {
                continue;
            }
            let mut section_nodes = vec![Node::List { items }];
            if truncated {
                section_nodes.push(Node::Badge {
                    text: format!("Showing first {MAX_PER_KIND} matches"),
                    tone: Tone::Warning,
                });
            }
            nodes.push(Node::Section {
                title: Some(category.title.into()),
                nodes: section_nodes,
            });
        }
    }

    Ok(View { nodes })
}
