//! Files & git: a project's files and what changed in them, with one of
//! them open beside the list.
mod tree;
pub mod view;

use crate::gateway::{self, Fresh, Line};
use crate::layout::{Column, Framed};
use crate::pages::Shell;
use crate::places::Place;
use crate::ui::{self, Colors, Shades as _, Tone};
use a206_core::files::{Area, Change, ChangeKind, GitStatus};
use a206_core::{Command, ErrorReport, Id, Project, Reply};
use future_css_gpui::IconName;
use future_css_gpui::components::{EmptyState, Icon, IconSize};
use gpui_kit::component::tree::{TreeEvent, TreeState, tree};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, ClickEvent, Context, Div, Entity, Window, div, px, uniform_list};
use std::collections::BTreeSet;
use std::ops::Range;
use std::rc::Rc;
use tree::{Changed, Folders};
use view::{FileView, Follow, Shown};

/// What the list beside the file lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Listed {
    Files,
    Changes,
}

pub struct FilesPage {
    shell: Shell,
    /// What was chosen; the first project until one is.
    project: Option<Id>,
    listed: Listed,
    /// The folders that are open, as [`Folders`] names them.
    open: BTreeSet<String>,
    folders: Fresh<Folders>,
    status: Fresh<Rc<GitStatus>>,
    tree: Entity<TreeState>,
    /// What the tree was made of.
    planted: Folders,
    /// The file last picked in the tree.
    picked: Option<String>,
    view: Option<Entity<FileView>>,
}

/// The files Git tells about, read from the text it answers with.
pub fn status(reply: Reply) -> Result<Rc<GitStatus>, ErrorReport> {
    match reply {
        Reply::Text(text) => Ok(Rc::new(GitStatus::parse(&text))),
        _ => Err(gateway::unexpected("what Git says")),
    }
}

/// The entries of each of `folders`, or why one could not be read.
pub async fn list(line: Line, project: Id, folders: BTreeSet<String>) -> Folders {
    let mut found = Folders::new();
    for folder in folders {
        let command = Command::ListFiles {
            project,
            path: folder.trim_end_matches('/').to_owned(),
        };
        let entries = line.ask(command).await.and_then(|reply| match reply {
            Reply::Files(entries) => Ok(entries),
            _ => Err(gateway::unexpected("a folder")),
        });
        found.insert(folder, entries);
    }
    found
}

/// The project a page on one shows: the `chosen` one, or the first.
pub fn project_of<'a>(shell: &Shell, chosen: Option<Id>, cx: &'a App) -> Option<&'a Project> {
    let projects = &shell.gateway.read(cx).snapshot.projects;
    projects
        .iter()
        .find(|project| Some(project.id) == chosen)
        .or_else(|| projects.first())
}

/// Which project the page is on.
pub fn project_choice(
    shell: &Shell,
    current: Id,
    on_pick: impl Fn(Id, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let projects = &shell.gateway.read(cx).snapshot.projects;
    let options = projects
        .iter()
        .map(|project| (project.id, project.name.clone().into()))
        .collect();
    ui::choice("Project", &current, options, on_pick)
}

/// What a page on a project shows without one.
pub fn no_project(icon: IconName, title: &'static str, shell: &Shell, cx: &App) -> Div {
    let shell = shell.clone();
    ui::page(
        "no-project",
        icon,
        title,
        div(),
        EmptyState::new("no-project-empty", "No projects yet")
            .icon(IconName::Folder)
            .description("Files belong to a project.")
            .action(ui::button(
                "files",
                "Open projects",
                future_css_gpui::components::ButtonVariant::Primary,
                true,
                move |_, window, cx| shell.go(Place::Projects, window, cx),
            )),
        cx,
    )
}

impl FilesPage {
    pub fn new(shell: Shell, cx: &mut Context<Self>) -> Self {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        let tree = cx.new(|cx| TreeState::new(cx));
        cx.observe(&tree, |this, _, cx| this.pick(cx)).detach();
        cx.subscribe(&tree, |this, _, event, cx| {
            match event {
                TreeEvent::Expanded(folder) => this.open.insert(folder.to_string()),
                TreeEvent::Collapsed(folder) => this.open.remove(folder.as_ref()),
            };
            this.folders.again();
            cx.notify();
        })
        .detach();
        Self {
            shell,
            project: None,
            listed: Listed::Files,
            open: BTreeSet::new(),
            folders: Fresh::from_disk(),
            status: Fresh::from_disk(),
            tree,
            planted: Folders::new(),
            picked: None,
            view: None,
        }
    }

    /// Show the files of `project`.
    pub fn show(&mut self, project: Id, cx: &mut Context<Self>) {
        if self.project_id(cx) != Some(project) {
            self.open.clear();
            self.folders.forget();
            self.status.forget();
            self.view = None;
            self.picked = None;
        }
        self.project = Some(project);
        cx.notify();
    }

    /// Read everything again: other programs change files too.
    pub fn reread(&mut self, cx: &mut Context<Self>) {
        self.folders.again();
        self.status.again();
        if let Some(view) = &self.view {
            view.update(cx, |view, cx| view.reread(cx));
        }
        cx.notify();
    }

    pub fn active_project(&self, cx: &App) -> Option<Id> {
        self.project_id(cx)
    }

    fn project_id(&self, cx: &App) -> Option<Id> {
        project_of(&self.shell, self.project, cx).map(|project| project.id)
    }

    fn refresh(&mut self, project: Id, cx: &mut Context<Self>) {
        let gateway = self.shell.gateway.clone();
        gateway::keep_fresh_by(
            self,
            &gateway,
            |this| &mut this.folders,
            |this, line| {
                let mut folders = this.open.clone();
                folders.insert(String::new());
                async move { Ok(list(line, project, folders).await) }
            },
            cx,
        );
        gateway::keep_fresh(
            self,
            &gateway,
            |this| &mut this.status,
            |_| Command::GitStatus { project },
            status,
            cx,
        );
        self.plant(cx);
        if let Some(view) = &self.view {
            let changes = self.changes_of(&view.read(cx).path.clone());
            view.update(cx, |view, cx| view.take_changes(changes, cx));
        }
    }

    /// Make the tree of what was read, unless it already is.
    fn plant(&mut self, cx: &mut Context<Self>) {
        let empty = Folders::new();
        let folders = self.folders.value.as_ref().unwrap_or(&empty);
        if *folders == self.planted {
            return;
        }
        self.planted = folders.clone();
        let items = tree::items(folders, &self.open, "");
        let picked = self.picked.clone();
        self.tree.update(cx, |tree, cx| {
            tree.set_items(items, cx);
            if let Some(at) = picked.and_then(|path| tree.index_of(&path.into())) {
                tree.set_selected_index(Some(at), cx);
            }
        });
    }

    /// Open the file the tree has selected, once.
    fn pick(&mut self, cx: &mut Context<Self>) {
        let tree = self.tree.read(cx);
        let Some(item) = tree.selected_item() else {
            return;
        };
        if item.is_folder() || item.is_disabled() || self.picked.as_deref() == Some(&*item.id) {
            return;
        }
        let path = item.id.to_string();
        self.picked = Some(path.clone());
        self.open_file(path, Shown::File, cx);
    }

    fn changes_of(&self, path: &str) -> Vec<Change> {
        let status = self.status.value.iter();
        status
            .flat_map(|status| &status.changes)
            .filter(|change| change.path == path)
            .cloned()
            .collect()
    }

    fn open_file(&mut self, path: String, shown: Shown, cx: &mut Context<Self>) {
        let Some(project) = self.project_id(cx) else {
            return;
        };
        let changes = self.changes_of(&path);
        if let Some(view) = self.view.as_ref().filter(|v| v.read(cx).path == path) {
            view.update(cx, |view, cx| view.show(shown, cx));
        } else {
            let shell = self.shell.clone();
            let view = cx.new(|cx| FileView::new(shell, project, path, shown, changes, cx));
            cx.subscribe(&view, |this, _, Follow(path), cx| {
                this.pick_none(cx);
                this.open_file(path.clone(), Shown::File, cx);
            })
            .detach();
            self.view = Some(view);
        }
        cx.notify();
    }

    /// What is open did not come from the tree.
    fn pick_none(&mut self, cx: &mut Context<Self>) {
        self.picked = None;
        self.tree
            .update(cx, |tree, cx| tree.set_selected_index(None, cx));
    }

    /// Show a change: what differs, or the file where there is nothing to
    /// compare it with. A folder Git does not track opens in the tree.
    fn open_change(&mut self, change: &Change, cx: &mut Context<Self>) {
        self.pick_none(cx);
        if change.path.ends_with('/') {
            let ends = change.path.match_indices('/');
            self.open
                .extend(ends.map(|(at, _)| change.path[..=at].to_owned()));
            self.planted = Folders::new();
            self.folders.again();
            self.listed = Listed::Files;
            cx.notify();
            return;
        }
        let shown = match change.area {
            Area::Conflict | Area::Untracked => Shown::File,
            area => Shown::Change(area),
        };
        self.open_file(change.path.clone(), shown, cx);
    }

    fn list(&self, project: Id, cx: &mut Context<Self>) -> Framed {
        let this = cx.entity().downgrade();
        let choice = project_choice(
            &self.shell,
            project,
            move |project, _, cx| {
                this.update(cx, |this, cx| this.show(project, cx)).ok();
            },
            cx,
        );
        let this = cx.entity().downgrade();
        let listed = ui::segmented(
            "files-listed",
            self.listed,
            &[(Listed::Files, "Files"), (Listed::Changes, "Changes")],
            move |listed, _, cx| {
                this.update(cx, |this, cx| {
                    this.listed = listed;
                    cx.notify();
                })
                .ok();
            },
            cx,
        );
        let changed = self.status.value.as_ref().map_or(0, |s| s.changes.len());
        let tools = div()
            .px_3()
            .pt_2()
            .pb_1()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().flex().child(choice))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(listed)
                    .when(changed > 0, |row| {
                        row.child(ui::chip(changed.to_string(), Tone::Warning, cx))
                    }),
            );
        let rows = match self.listed {
            Listed::Files => self.files(cx),
            Listed::Changes => self.changes(cx),
        };
        ui::list_pane(
            Column::Files,
            Some(ui::refresh(
                cx.listener(|this, _: &ClickEvent, _, cx| this.reread(cx)),
            )),
            Some(tools.into_any_element()),
            rows,
            cx,
        )
    }

    fn files(&self, cx: &App) -> AnyElement {
        if self.folders.value.is_none() {
            return div()
                .px_3()
                .py_2()
                .child(ui::muted("Reading files…", cx))
                .into_any_element();
        }
        let sizes = tree::sizes(&self.planted);
        let changed = Changed::of(self.status.value.as_deref());
        tree(&self.tree, move |at, entry, selected, _, cx| {
            tree::row(at, entry, selected, &sizes, &changed, cx)
        })
        .py_1()
        .size_full()
        .into_any_element()
    }

    fn changes(&self, cx: &mut Context<Self>) -> AnyElement {
        let column = div().flex().flex_col().size_full();
        let Some(status) = self.status.value.clone() else {
            return column
                .p_3()
                .child(match &self.status.failure {
                    None => ui::muted("Asking Git…", cx),
                    Some(_) if self.has_no_repository() => {
                        ui::muted("This project has no Git repository.", cx)
                    }
                    Some(report) => ui::problem("Git could not read this project", report, cx),
                })
                .into_any_element();
        };
        let rows = Rc::new(rows(&status));
        let shown = self.view.as_ref().and_then(|view| view.read(cx).change());
        let count = rows.len();
        column
            .children(status.branch.as_ref().map(|branch| branch_line(branch, cx)))
            .when(count == 0, |column| {
                column.child(
                    div()
                        .px_3()
                        .py_2()
                        .child(ui::muted("Nothing changed since the last commit.", cx)),
                )
            })
            .child(
                uniform_list(
                    "changes",
                    count,
                    cx.processor(move |_, range: Range<usize>, _, cx| {
                        range
                            .map(|at| change_row(&rows[at], shown.as_ref(), cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .flex_1()
                .min_h_0(),
            )
            .into_any_element()
    }

    /// Whether Git failed because there is nothing for it to read.
    fn has_no_repository(&self) -> bool {
        let root = self.planted.get("");
        root.and_then(|root| root.as_ref().ok())
            .is_some_and(|entries| !entries.iter().any(|entry| entry.name == ".git"))
    }
}

/// A line of the list of changes.
enum Row {
    Area(Area, usize),
    Change(Change),
}

fn rows(status: &GitStatus) -> Vec<Row> {
    let mut rows = Vec::new();
    for area in Area::ALL {
        let count = status.within(area).count();
        if count > 0 {
            rows.push(Row::Area(area, count));
            rows.extend(status.within(area).cloned().map(Row::Change));
        }
    }
    rows
}

fn change_row(row: &Row, shown: Option<&Change>, cx: &mut Context<FilesPage>) -> AnyElement {
    let change = match row {
        Row::Area(area, count) => {
            return div()
                .h(px(32.))
                .child(ui::list_heading(format!("{} · {count}", area.words())))
                .into_any_element();
        }
        Row::Change(change) => change.clone(),
    };
    let area = change.area.words();
    let selector = format!("{area}:{}", change.path);
    let current = shown.is_some_and(|shown| *shown == change);
    let row = ui::list_row(format!("change-{selector}"), current, cx)
        .debug_selector(move || selector)
        .child(path_label(&change.path, current, cx))
        .child(kind_word(change.kind, current, cx))
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.open_change(&change, cx)));
    div().w_full().child(row).into_any_element()
}

/// The name of the file or folder at `path`, and in which folder it is.
pub fn path_label(path: &str, current: bool, cx: &App) -> Div {
    let trimmed = path.trim_end_matches('/');
    let (folder, name) = trimmed.rsplit_once('/').unwrap_or(("", trimmed));
    let icon = if path.ends_with('/') {
        IconName::Folder
    } else {
        IconName::File
    };
    let c = Colors::of(cx);
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .gap_1p5()
        .child(Icon::new("path-icon", icon).size(IconSize::Sm).decorative())
        .child(
            div()
                .flex_none()
                .max_w_full()
                .truncate()
                .child(name.to_owned()),
        )
        .child(
            ui::clipped(folder.to_owned())
                .text_xs()
                .when(!current, |b| b.text_color(c.muted)),
        )
}

/// How a file changed, in its color; on the row in use, in the row's.
fn kind_word(kind: ChangeKind, current: bool, cx: &App) -> Div {
    let tone = match kind {
        ChangeKind::Added | ChangeKind::Copied => Tone::Success,
        ChangeKind::Deleted => Tone::Danger,
        ChangeKind::Renamed | ChangeKind::Type => Tone::Info,
        ChangeKind::Modified => Tone::Warning,
    };
    div()
        .flex_none()
        .text_xs()
        .when(!current, |b| b.text_color(tone.text(&Colors::of(cx))))
        .child(kind.words())
}

/// The branch the project is on, and how far it is from the one it follows.
fn branch_line(branch: &a206_core::files::Branch, cx: &App) -> Div {
    let name = match &branch.name {
        Some(name) if branch.unborn => format!("{name} (no commits yet)"),
        Some(name) => name.clone(),
        None => "No branch: a commit is checked out".to_owned(),
    };
    let c = Colors::of(cx);
    div()
        .px_3()
        .py_2()
        .flex_none()
        .flex()
        .flex_col()
        .gap_0p5()
        .border_b_1()
        .border_color(c.border_subtle)
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_sm()
                .child(
                    Icon::new("branch", IconName::GitBranch)
                        .size(IconSize::Sm)
                        .color(c.accent_text)
                        .decorative(),
                )
                .child(ui::clipped(name)),
        )
        .children(
            branch
                .upstream
                .as_ref()
                .map(|upstream| ui::small(upstream.words(), cx)),
        )
}

impl Render for FilesPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(project) = self.project_id(cx) else {
            return no_project(IconName::File, "Files & git", &self.shell, cx);
        };
        self.refresh(project, cx);
        let body = match &self.view {
            Some(view) => view.clone().into_any_element(),
            None => EmptyState::new("no-file", "No file open")
                .icon(IconName::File)
                .description("Choose a file or a change from the list.")
                .into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .bg(Colors::of(cx).canvas)
            .child(self.list(project, cx))
            .child(div().flex_1().min_w_0().h_full().child(body))
    }
}
