//! Memory: a project's notes, found by their words, and one of them open.
mod add;
mod found;

use crate::extensions::details;
use crate::files::view::{FileView, Follow, Shown};
use crate::files::{no_project, path_label, project_choice, project_of};
use crate::gateway::{self, Fresh, Line};
use crate::layout::{Column, Framed};
use crate::pages::Shell;
use crate::ui::{self, Colors, Pressable as _};
use a206_core::extension::{Args, Value};
use a206_core::files::EntryKind;
use a206_core::{Capability, Command, ErrorReport, Id, Reply};
use found::{Found, Hit};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, EmptyState};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, ClickEvent, Context, Div, Entity, Task, Window, div};
use std::time::Duration;

/// The extension that searches notes and adds to them, for the user as for
/// agents.
const EXTENSION: &str = "agent206.memory";
/// The note at the project's root, which only the user writes.
const ROOT: &str = "MEMORY.md";
/// The folder every other note is in.
const FOLDER: &str = "memory/";
/// How far below it the extension looks.
const DEPTH: usize = 8;
/// The most folders the page lists.
const FOLDERS: usize = 256;
/// The most the extension finds at once.
const RESULTS: i64 = 20;
/// How long typing rests before it searches.
const REST: Duration = Duration::from_millis(300);

/// The notes of a project, by path.
#[derive(Debug, Default)]
struct Notes {
    paths: Vec<String>,
    /// Folders that could not be read.
    unread: Vec<(String, ErrorReport)>,
    /// There are more folders than the page lists.
    more: bool,
}

pub struct MemoryPage {
    shell: Shell,
    project: Option<Id>,
    notes: Fresh<Notes>,
    words: Entity<InputState>,
    /// What the words found, once they did.
    found: Option<Result<Found, ErrorReport>>,
    /// The search under way; a later one replaces it.
    searching: Option<Task<()>>,
    view: Option<Entity<FileView>>,
}

/// Run the memory extension's `tool` in `project`.
fn tool(project: Id, tool: &str, args: impl IntoIterator<Item = (&'static str, Value)>) -> Command {
    Command::CallTool {
        extension: EXTENSION.to_owned(),
        tool: tool.to_owned(),
        args: args
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value))
            .collect::<Args>(),
        project: Some(project),
    }
}

/// The notes of `project`: the files the memory extension reads.
async fn read_notes(line: Line, project: Id) -> Result<Notes, ErrorReport> {
    let list = async |path: &str| {
        let path = path.trim_end_matches('/').to_owned();
        match line.ask(Command::ListFiles { project, path }).await? {
            Reply::Files(entries) => Ok(entries),
            _ => Err(gateway::unexpected("a folder")),
        }
    };
    let mut notes = Notes::default();
    let root = list("").await?;
    let has = |name, kind| root.iter().any(|e| e.name == name && e.kind == kind);
    if has(ROOT, EntryKind::File) {
        notes.paths.push(ROOT.to_owned());
    }
    let mut folders = vec![];
    if has(FOLDER.trim_end_matches('/'), EntryKind::Directory) {
        folders.push((FOLDER.to_owned(), 0));
    }
    let mut listed = 0;
    while let Some((folder, depth)) = folders.pop() {
        listed += 1;
        if listed > FOLDERS {
            notes.more = true;
            break;
        }
        let mut entries = match list(&folder).await {
            Ok(entries) => entries,
            Err(report) => {
                notes.unread.push((folder, report));
                continue;
            }
        };
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        entries.retain(|entry| !entry.name.starts_with('.'));
        for entry in &entries {
            if entry.kind == EntryKind::File && entry.name.ends_with(".md") {
                notes.paths.push(format!("{folder}{}", entry.name));
            }
        }
        // The last one pushed is read next.
        for entry in entries.iter().rev() {
            if entry.kind == EntryKind::Directory && depth < DEPTH {
                folders.push((format!("{folder}{}/", entry.name), depth + 1));
            }
        }
    }
    Ok(notes)
}

impl MemoryPage {
    pub fn new(shell: Shell, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        let words = cx.new(|cx| InputState::new(window, cx).placeholder("Search notes"));
        cx.subscribe(&words, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => this.search(REST, cx),
            InputEvent::PressEnter { .. } => this.search(Duration::ZERO, cx),
            _ => {}
        })
        .detach();
        Self {
            shell,
            project: None,
            notes: Fresh::from_disk(),
            words,
            found: None,
            searching: None,
            view: None,
        }
    }

    pub fn active_project(&self, cx: &App) -> Option<Id> {
        self.project_id(cx)
    }

    /// Show the notes of `project`.
    pub fn show(&mut self, project: Id, cx: &mut Context<Self>) {
        if self.project_id(cx) != Some(project) {
            self.notes.forget();
            self.view = None;
            self.found = None;
        }
        self.project = Some(project);
        self.search(Duration::ZERO, cx);
        cx.notify();
    }

    /// Read everything again: agents write notes too.
    pub fn reread(&mut self, cx: &mut Context<Self>) {
        self.notes.again();
        if let Some(view) = &self.view {
            view.update(cx, |view, cx| view.reread(cx));
        }
        self.search(Duration::ZERO, cx);
        cx.notify();
    }

    fn project_id(&self, cx: &App) -> Option<Id> {
        project_of(&self.shell, self.project, cx).map(|project| project.id)
    }

    /// Whether the extension may do what needs `capability`.
    fn may(&self, capability: Capability, cx: &App) -> bool {
        let gateway = self.shell.gateway.read(cx);
        let mut needs = [Capability::ReadWorkspace, capability].into_iter();
        gateway.snapshot.plugin(EXTENSION).is_some_and(|plugin| {
            plugin.enabled && needs.all(|needed| plugin.granted.contains(&needed))
        })
    }

    /// Search for the words written, once they have rested.
    fn search(&mut self, rest: Duration, cx: &mut Context<Self>) {
        let query = self.words.read(cx).value().trim().to_owned();
        // Words written while it was allowed are of no use once it is not.
        let searches = !query.is_empty() && self.may(Capability::ReadWorkspace, cx);
        let (Some(project), true) = (self.project_id(cx), searches) else {
            self.searching = None;
            self.found = None;
            cx.notify();
            return;
        };
        let args = [
            ("query", Value::Str(query)),
            ("max_results", Value::Int(RESULTS)),
        ];
        let command = tool(project, "memory_search", args);
        let line = self.shell.gateway.read(cx).line();
        self.searching = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(rest).await;
            let found = line.ask(command).await.and_then(|reply| match reply {
                Reply::Text(text) => Ok(Found::parse(&text)),
                _ => Err(gateway::unexpected("notes")),
            });
            this.update(cx, |this, cx| {
                this.found = Some(found);
                this.searching = None;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Open the note at `path`, from `line` when the words were found there.
    fn open_note(&mut self, path: String, line: Option<u32>, cx: &mut Context<Self>) {
        let Some(project) = self.project_id(cx) else {
            return;
        };
        let same = self.view.clone().filter(|view| view.read(cx).path == path);
        let view = same.unwrap_or_else(|| {
            let shell = self.shell.clone();
            let view = cx.new(|cx| FileView::new(shell, project, path, Shown::File, vec![], cx));
            cx.subscribe(&view, |this, _, Follow(path), cx| {
                this.open_note(path.clone(), None, cx);
            })
            .detach();
            view
        });
        if let Some(line) = line {
            view.update(cx, |view, cx| view.show_line(line, cx));
        }
        self.view = Some(view);
        cx.notify();
    }

    /// Show the note at `path`, which was just added to.
    fn added(&mut self, path: String, cx: &mut Context<Self>) {
        self.open_note(path, None, cx);
        self.reread(cx);
    }

    fn add(&self, project: Id, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.view.as_ref().map(|view| view.read(cx).path.clone());
        add::open(
            &self.shell,
            project,
            open,
            cx.entity().downgrade(),
            window,
            cx,
        );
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
        let ready = self.shell.gateway.read(cx).ready();
        let add = ui::button(
            "memory",
            "Add note",
            ButtonVariant::Secondary,
            ready && self.may(Capability::WriteWorkspace, cx),
            cx.listener(move |this, _: &ClickEvent, window, cx| this.add(project, window, cx)),
        );
        let refresh = ui::refresh(cx.listener(|this, _: &ClickEvent, _, cx| this.reread(cx)));
        let mut tools = div().px_3().pt_2().pb_1().flex().flex_col().gap_2().child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().min_w_0().flex().child(choice))
                .child(refresh),
        );
        let searches = self.may(Capability::ReadWorkspace, cx);
        if searches {
            let search = Input::new(&self.words)
                .aria_label("Search notes")
                .prefix(Icon::new(gpui_kit::assets::IconName::Search).small())
                .cleanable(true);
            tools = tools.child(ui::filled("Search notes", search));
        }
        tools = tools.children(self.lacking(cx));
        let rows = match self.found.as_ref().filter(|_| searches) {
            Some(found) => self.results(found, cx),
            None => self.notes(cx),
        };
        ui::list_pane(
            Column::Memory,
            Some(add.into_any_element()),
            Some(tools.into_any_element()),
            rows,
            cx,
        )
    }

    /// What the extension still needs before notes can be searched and added,
    /// and the way to give it.
    fn lacking(&self, cx: &App) -> Option<Div> {
        let says = if !self.may(Capability::ReadWorkspace, cx) {
            "Searching and adding notes is off"
        } else if !self.may(Capability::WriteWorkspace, cx) {
            "Adding notes is off"
        } else {
            return None;
        };
        let plugin = self.shell.gateway.read(cx).snapshot.plugin(EXTENSION)?;
        let (shell, plugin) = (self.shell.clone(), plugin.clone());
        let what = if plugin.enabled {
            "Allow it…"
        } else {
            "Turn it on…"
        };
        Some(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(ui::small(says, cx).flex_1())
                .child(ui::button(
                    "memory",
                    what,
                    ButtonVariant::Secondary,
                    true,
                    move |_, window, cx| details::open(&shell, &plugin, window, cx),
                )),
        )
    }

    /// Every note, by its path.
    fn notes(&self, cx: &mut Context<Self>) -> Div {
        let rows = div().flex().flex_col().py_1();
        let failed = self.notes.failure.as_ref().map(|report| {
            div()
                .p_2()
                .child(ui::problem("Notes were not read", report, cx))
        });
        let Some(notes) = &self.notes.value else {
            let reading = failed.is_none();
            return rows.children(failed).when(reading, |rows| {
                rows.child(div().px_3().py_2().child(ui::muted("Reading notes…", cx)))
            });
        };
        let shown = self.view.as_ref().map(|view| view.read(cx).path.clone());
        let mut rows = rows.children(failed);
        for path in &notes.paths {
            let (path, selector) = (path.clone(), format!("note:{path}"));
            let current = shown.as_ref() == Some(&path);
            rows = rows.child(
                ui::list_row(selector.clone(), current, cx)
                    .debug_selector(move || selector)
                    .child(path_label(&path, current, cx))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.open_note(path.clone(), None, cx);
                    })),
            );
        }
        for (folder, report) in &notes.unread {
            let what = format!("{folder} was not read");
            rows = rows.child(div().p_2().child(ui::problem(&what, report, cx)));
        }
        rows.when(notes.paths.is_empty() && notes.unread.is_empty(), |rows| {
            rows.child(div().px_3().py_2().child(ui::muted("No notes yet", cx)))
        })
        .when(notes.more, |rows| {
            rows.child(
                div()
                    .px_3()
                    .py_2()
                    .child(ui::small("More folders are not listed", cx)),
            )
        })
    }

    /// Where the words were found.
    fn results(&self, found: &Result<Found, ErrorReport>, cx: &mut Context<Self>) -> Div {
        let rows = div().flex().flex_col().py_1();
        let found = match found {
            Ok(found) => found,
            Err(report) => {
                let what = "Notes were not searched";
                return rows.child(div().p_2().child(ui::problem(what, report, cx)));
            }
        };
        let rows = rows.children(found.hits.iter().map(|hit| self.hit(hit, cx)));
        rows.children(found.says.iter().map(|says| {
            div()
                .px_3()
                .py_2()
                .child(ui::small(says.clone(), cx).whitespace_normal())
        }))
    }

    fn hit(&self, hit: &Hit, cx: &mut Context<Self>) -> AnyElement {
        let c = Colors::of(cx);
        let selector = format!("hit:{}:{}", hit.path, hit.line);
        let (path, line) = (hit.path.clone(), hit.line);
        div()
            .id(gpui_kit::SharedString::from(selector.clone()))
            .debug_selector(move || selector)
            .mx_1()
            .px_2()
            .py_1p5()
            .rounded_md()
            .pressable(cx)
            .hover(|row| row.bg(c.hover))
            .flex()
            .flex_col()
            .gap_0p5()
            .text_sm()
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(path_label(&hit.path, false, cx))
                    .child(ui::small(format!("line {line}"), cx).flex_none()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(c.muted)
                    .line_clamp(3)
                    .child(hit.text.clone()),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.open_note(path.clone(), Some(line), cx);
            }))
            .into_any_element()
    }
}

impl Render for MemoryPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(project) = self.project_id(cx) else {
            return no_project(IconName::Bookmark, "Memory", &self.shell, cx);
        };
        let gateway = self.shell.gateway.clone();
        gateway::keep_fresh_by(
            self,
            &gateway,
            |this| &mut this.notes,
            |_, line| read_notes(line, project),
            cx,
        );
        // The first note says the most, so it is there without a click.
        let first = self
            .notes
            .value
            .as_ref()
            .and_then(|notes| notes.paths.first());
        if let (None, Some(first)) = (&self.view, first.cloned()) {
            self.open_note(first, None, cx);
        }
        let body = match &self.view {
            Some(view) => view.clone().into_any_element(),
            None => EmptyState::new("no-note", "No notes yet")
                .icon(IconName::Bookmark)
                .description("Notes are what agents remember about this project from one conversation to the next.")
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
