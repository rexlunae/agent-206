//! A project's folders as a tree: what was read of them, as rows.
use super::kind_word;
use crate::ui::{self, Colors};
use a206_core::ErrorReport;
use a206_core::files::{Area, ChangeKind, DirEntry, EntryKind, GitStatus};
use future_css_gpui::IconName;
use future_css_gpui::components::{Icon, IconSize};
use gpui_kit::component::list::ListItem;
use gpui_kit::component::tree::{TreeEntry, TreeItem};
use gpui_kit::prelude::*;
use gpui_kit::{App, SharedString, div, px};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

/// The folders that were read, by path: the project's own is empty, and
/// every other ends with `/`.
pub type Folders = BTreeMap<String, Result<Vec<DirEntry>, ErrorReport>>;

/// The rows below `folder`, with those of the folders that are `open`.
pub fn items(folders: &Folders, open: &BTreeSet<String>, folder: &str) -> Vec<TreeItem> {
    let said = |words: String| {
        let id = format!("{folder}\0");
        vec![TreeItem::new(id, words).disabled(true)]
    };
    let entries = match folders.get(folder) {
        None => return vec![],
        Some(Err(report)) => return said(format!("{report}")),
        Some(Ok(entries)) => entries,
    };
    // Git's own folder is not one of the project's files.
    let mut entries: Vec<_> = entries.iter().filter(|e| e.name != ".git").collect();
    if entries.is_empty() {
        return said("Empty folder".to_owned());
    }
    entries.sort_by_cached_key(|entry| {
        let is_folder = entry.kind == EntryKind::Directory;
        (!is_folder, entry.name.to_lowercase(), entry.name.clone())
    });
    entries
        .into_iter()
        .map(|entry| {
            let path = format!("{folder}{}", entry.name);
            match entry.kind {
                EntryKind::Directory => {
                    let path = path + "/";
                    TreeItem::new(path.clone(), entry.name.clone())
                        .folder(true)
                        .expanded(open.contains(&path))
                        .children(items(folders, open, &path))
                }
                // A socket or a device holds nothing to read.
                EntryKind::Other => TreeItem::new(path, entry.name.clone()).disabled(true),
                EntryKind::File | EntryKind::Symlink => TreeItem::new(path, entry.name.clone()),
            }
        })
        .collect()
}

/// How large each file is, by its path.
pub fn sizes(folders: &Folders) -> Rc<HashMap<String, u64>> {
    let files = folders.iter().flat_map(|(folder, entries)| {
        let entries = entries.iter().flatten();
        entries.filter_map(move |entry| Some((format!("{folder}{}", entry.name), entry.size?)))
    });
    Rc::new(files.collect())
}

/// How files changed, by path.
#[derive(Default)]
pub struct Changed {
    files: HashMap<String, ChangeKind>,
    /// Folders Git does not track: everything in them is new.
    folders: Vec<String>,
}

impl Changed {
    pub fn of(status: Option<&GitStatus>) -> Self {
        let mut changed = Self::default();
        for change in status.iter().flat_map(|status| &status.changes) {
            if change.area == Area::Untracked && change.path.ends_with('/') {
                changed.folders.push(change.path.clone());
            } else {
                changed.files.insert(change.path.clone(), change.kind);
            }
        }
        changed
    }

    fn kind(&self, path: &str) -> Option<ChangeKind> {
        self.files.get(path).copied().or_else(|| {
            let new = self.folders.iter().any(|folder| path.starts_with(folder));
            new.then_some(ChangeKind::Added)
        })
    }
}

/// A row of the tree: a folder that opens, or a file with how it changed or
/// how large it is.
pub fn row(
    at: usize,
    entry: &TreeEntry,
    selected: bool,
    sizes: &HashMap<String, u64>,
    changed: &Changed,
    cx: &App,
) -> ListItem {
    let c = Colors::of(cx);
    let item = entry.item();
    let path = item.id.to_string();
    let icon = |name: &'static str, icon| {
        Icon::new(SharedString::from(format!("{name}-{at}")), icon)
            .size(IconSize::Sm)
            .decorative()
    };
    let chevron = if entry.is_expanded() {
        IconName::ChevronDown
    } else {
        IconName::ChevronEnd
    };
    let says = path.ends_with('\0');
    let beside = match changed.kind(&path) {
        Some(kind) => Some(kind_word(kind, selected, cx)),
        None => sizes
            .get(&path)
            .map(|size| ui::small(a206_core::words::bytes(*size), cx).flex_none()),
    };
    let selector = format!("file:{path}");
    ListItem::new(at).selected(selected).px_0().py_0().child(
        div()
            .debug_selector(move || selector)
            .w_full()
            .h(px(28.))
            .pl(px(12. + 14. * entry.depth() as f32))
            .pr_3()
            .flex()
            .items_center()
            .gap_1p5()
            .text_sm()
            .child(
                div()
                    .w(px(16.))
                    .flex_none()
                    .when(entry.is_folder(), |b| b.child(icon("chevron", chevron))),
            )
            .when(entry.is_folder(), |b| {
                b.child(icon("folder", IconName::Folder).color(c.accent_text))
            })
            .when(!entry.is_folder() && !says, |b| {
                b.child(icon("file", IconName::File))
            })
            .child(
                ui::clipped(item.label.clone())
                    .when(entry.is_disabled(), |b| b.text_color(c.muted)),
            )
            .children(beside),
    )
}
