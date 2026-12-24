//! One file of a project: its text, or what changed in it.
use crate::gateway::{self, Fresh};
use crate::pages::Shell;
use crate::ui::{self, Colors, Tone};
use a206_core::files::{Area, Change, ChangeKind, GitDiff};
use a206_core::{Command, ErrorReport, Id, Reply};
use future_css_gpui::IconName;
use future_css_gpui::components::EmptyState;
use gpui_kit::component::diff::{Diff, DiffFile, DiffMode, DiffParseOptions, DiffState};
use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::component::text::TextView;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, ClipboardItem, Context, Entity, EventEmitter, SharedString, Window, div, px,
};

/// What a [`FileView`] shows of its file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    File,
    /// The change in this area.
    Change(Area),
}

/// A link in the file leads to this file of the project.
pub struct Follow(pub String);

#[derive(Debug, Clone, PartialEq)]
enum Body {
    Text(SharedString),
    Diff(GitDiff),
}

pub struct FileView {
    shell: Shell,
    project: Id,
    /// Below the project, `/`-separated.
    pub path: String,
    shown: Shown,
    /// What Git says of the file.
    changes: Vec<Change>,
    body: Fresh<Body>,
    /// What `drawing` was made of.
    drawn: Option<Body>,
    drawing: Drawing,
    /// Markdown is shown as it reads, not as it is written.
    rendered: bool,
    split: bool,
    /// The line to start at, counted from 1.
    line: Option<u32>,
}

/// What draws a body too long to lay out whole.
enum Drawing {
    None,
    Text(Entity<EditorState>),
    Diff(Entity<DiffState>),
    /// Text that came as a diff but does not read as one.
    Raw(SharedString),
}

impl EventEmitter<Follow> for FileView {}

fn body(reply: Reply) -> Result<Body, ErrorReport> {
    match reply {
        Reply::Text(text) => Ok(Body::Text(text.into())),
        Reply::Diff(diff) => Ok(Body::Diff(diff)),
        _ => Err(gateway::unexpected("a file")),
    }
}

fn is_markdown(path: &str) -> bool {
    let name = path.to_ascii_lowercase();
    name.ends_with(".md") || name.ends_with(".markdown")
}

/// What the highlighter knows a file by: its ending, or its name.
fn language(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((before, ending)) if !before.is_empty() => ending,
        _ => name,
    }
}

/// `diff` under the header a patch has. The names in it only choose how it
/// is colored: the page says what the file is called.
fn patch(change: &Change, diff: &GitDiff) -> String {
    let name = change.path.rsplit('/').next().unwrap_or_default();
    let plain = |c: char| c.is_ascii_alphanumeric() || ".-_".contains(c);
    let name = if name.chars().all(plain) {
        name
    } else {
        "file"
    };
    let (mut before, mut after) = (format!("a/{name}"), format!("b/{name}"));
    match change.kind {
        ChangeKind::Added => before = "/dev/null".to_owned(),
        ChangeKind::Deleted => after = "/dev/null".to_owned(),
        _ => {}
    }
    format!("--- {before}\n+++ {after}\n{}", diff.text)
}

/// Where in the project a link in the file at `from` leads, unless it leads
/// out of it.
fn target(from: &str, link: &str) -> Option<String> {
    let link = link.split(['#', '?']).next().filter(|l| !l.is_empty())?;
    let has_scheme = link
        .split_once(':')
        .is_some_and(|(scheme, _)| !scheme.contains('/'));
    if has_scheme || link.starts_with("//") {
        return None;
    }
    let mut parts: Vec<&str> = match link.strip_prefix('/') {
        Some(_) => vec![],
        None => from.split('/').collect(),
    };
    parts.pop();
    for part in link.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

impl FileView {
    pub fn new(
        shell: Shell,
        project: Id,
        path: String,
        shown: Shown,
        changes: Vec<Change>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        Self {
            shell,
            project,
            path,
            shown,
            changes,
            body: Fresh::from_disk(),
            drawn: None,
            drawing: Drawing::None,
            rendered: true,
            split: false,
            line: None,
        }
    }

    pub fn show(&mut self, shown: Shown, cx: &mut Context<Self>) {
        if self.shown != shown {
            self.shown = shown;
            self.body.forget();
        }
        cx.notify();
    }

    /// Show the text as it is written, from `line` on.
    pub fn show_line(&mut self, line: u32, cx: &mut Context<Self>) {
        self.show(Shown::File, cx);
        self.rendered = false;
        self.line = Some(line);
        cx.notify();
    }

    pub fn reread(&mut self, cx: &mut Context<Self>) {
        self.body.again();
        cx.notify();
    }

    /// What Git says of the file now.
    pub fn take_changes(&mut self, changes: Vec<Change>, cx: &mut Context<Self>) {
        if self.changes != changes {
            self.changes = changes;
            // Committed or undone: there is nothing left to compare.
            if let Shown::Change(area) = self.shown
                && !self.changes.iter().any(|change| change.area == area)
            {
                self.show(Shown::File, cx);
            }
            cx.notify();
        }
    }

    /// The change that is shown.
    pub fn change(&self) -> Option<Change> {
        let area = match self.shown {
            Shown::Change(area) => area,
            Shown::File => self
                .changes
                .iter()
                .map(|change| change.area)
                .find(|area| matches!(area, Area::Conflict | Area::Untracked))?,
        };
        let mut changes = self.changes.iter();
        changes.find(|change| change.area == area).cloned()
    }

    /// Give `drawing` what was read, keeping the place it was scrolled to.
    fn draw(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.body.value != self.drawn {
            self.drawn = self.body.value.clone();
            self.drawing = match (
                &self.drawn,
                std::mem::replace(&mut self.drawing, Drawing::None),
            ) {
                (Some(Body::Text(text)), Drawing::Text(editor)) => {
                    editor.update(cx, |editor, cx| {
                        let at = editor.scroll_offset();
                        editor.set_value(text.clone(), window, cx);
                        editor.set_scroll_offset(at, cx);
                    });
                    Drawing::Text(editor)
                }
                (Some(Body::Text(text)), _) => {
                    let language = language(&self.path).to_owned();
                    Drawing::Text(cx.new(|cx| {
                        EditorState::new(window, cx)
                            .language(language)
                            .line_number(true)
                            .indent_guides(false)
                            .soft_wrap(is_markdown(&self.path))
                            .default_value(text.clone())
                    }))
                }
                (Some(Body::Diff(diff)), _) if diff.text.is_empty() => Drawing::None,
                (Some(Body::Diff(diff)), before) => self.compare(diff, before, cx),
                (None, _) => Drawing::None,
            };
        }
        if let (Drawing::Text(editor), Some(line)) = (&self.drawing, self.line)
            && !self.shows_markdown()
        {
            self.line = None;
            editor.update(cx, |editor, cx| {
                let at = gpui_kit::component::input::Position::new(line.saturating_sub(1), 0);
                editor.set_cursor_position(at, window, cx);
            });
        }
    }

    fn compare(&self, diff: &GitDiff, before: Drawing, cx: &mut Context<Self>) -> Drawing {
        let change = self.change().unwrap_or(Change {
            area: Area::Unstaged,
            kind: ChangeKind::Modified,
            path: self.path.clone(),
            from: None,
        });
        let options = DiffParseOptions::new().truncated_hunks(true);
        let files = match DiffFile::parse_with(&patch(&change, diff), options) {
            Ok(files) => files,
            Err(error) => {
                tracing::warn!(%error, "a diff could not be read");
                vec![]
            }
        };
        // Drawn as a diff, what is not one would be an empty page.
        if files.iter().all(|f| f.additions() + f.deletions() == 0) {
            return Drawing::Raw(diff.text.clone().into());
        }
        if let Drawing::Diff(state) = before {
            state.update(cx, |state, cx| state.set_files(files, cx));
            return Drawing::Diff(state);
        }
        let mode = self.mode();
        Drawing::Diff(cx.new(|cx| DiffState::new(files, cx).with_mode(mode)))
    }

    fn mode(&self) -> DiffMode {
        if self.split {
            DiffMode::Split
        } else {
            DiffMode::Unified
        }
    }

    fn shows_markdown(&self) -> bool {
        self.shown == Shown::File && self.rendered && is_markdown(&self.path)
    }

    /// The file or one of its changes, where there is a choice.
    fn shown_choice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let has = |area| self.changes.iter().any(|change| change.area == area);
        let (staged, unstaged) = (has(Area::Staged), has(Area::Unstaged));
        let name = |both| if staged && unstaged { both } else { "Changes" };
        let mut options = vec![(Shown::File, "File")];
        if staged {
            options.push((Shown::Change(Area::Staged), name("Staged")));
        }
        if unstaged {
            options.push((Shown::Change(Area::Unstaged), name("Not staged")));
        }
        // A deleted file has no text to go back to.
        if self.is_deleted() {
            options.remove(0);
        }
        if options.len() < 2 {
            return None;
        }
        let this = cx.entity().downgrade();
        Some(ui::segmented(
            "file-shown",
            self.shown,
            &options,
            move |shown, _, cx| {
                this.update(cx, |this, cx| this.show(shown, cx)).ok();
            },
            cx,
        ))
    }

    fn is_deleted(&self) -> bool {
        let deleted = |area| {
            let mut changes = self.changes.iter();
            changes.any(|c| c.area == area && c.kind == ChangeKind::Deleted)
        };
        deleted(Area::Unstaged)
            || deleted(Area::Staged) && !self.changes.iter().any(|c| c.area != Area::Staged)
    }

    /// How it is shown, where there is a choice.
    fn way_choice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let this = cx.entity().downgrade();
        match self.shown {
            Shown::File if is_markdown(&self.path) => Some(ui::segmented(
                "file-way",
                self.rendered,
                &[(true, "Rendered"), (false, "Source")],
                move |rendered, _, cx| {
                    this.update(cx, |this, cx| {
                        this.rendered = rendered;
                        cx.notify();
                    })
                    .ok();
                },
                cx,
            )),
            Shown::File => None,
            Shown::Change(_) => Some(ui::segmented(
                "diff-way",
                self.split,
                &[(false, "One column"), (true, "Side by side")],
                move |split, _, cx| {
                    this.update(cx, |this, cx| {
                        this.split = split;
                        let mode = this.mode();
                        if let Drawing::Diff(state) = &this.drawing {
                            state.update(cx, |state, cx| state.set_mode(mode, cx));
                        }
                        cx.notify();
                    })
                    .ok();
                },
                cx,
            )),
        }
    }

    fn menu(&self) -> AnyElement {
        let (path, text) = (self.path.clone(), self.drawn.clone());
        ui::more("File menu", true, move |mut menu, _, _| {
            let path = path.clone();
            menu = menu.item(ui::menu_item("Copy path").on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(path.clone()));
            }));
            if let Some(Body::Text(text)) = text.clone() {
                menu = menu.item(ui::menu_item("Copy text").on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
                }));
            }
            menu
        })
    }

    fn content(&self, cx: &mut Context<Self>) -> AnyElement {
        let nothing = |title: &'static str, words: String| {
            let says = EmptyState::new("file-nothing", title)
                .icon(IconName::File)
                .description(words);
            ui::filled(title, says)
        };
        let Some(drawn) = &self.drawn else {
            return match &self.body.failure {
                None => div()
                    .p_5()
                    .child(ui::muted("Reading…", cx))
                    .into_any_element(),
                Some(report) => nothing("This cannot be shown", format!("{report:#}")),
            };
        };
        match (drawn, &self.drawing) {
            (Body::Text(text), _) if text.is_empty() => {
                nothing("Empty file", "There is no text in it.".to_owned())
            }
            (Body::Text(text), _) if self.shows_markdown() => self.markdown(text, cx),
            (Body::Text(_), Drawing::Text(editor)) => Editor::new(editor)
                .readonly(true)
                .appearance(false)
                .bordered(false)
                .aria_label(self.path.clone())
                .size_full()
                .into_any_element(),
            (Body::Diff(diff), _) if diff.binary => {
                nothing("Not text", "Only text can be compared.".to_owned())
            }
            (Body::Diff(diff), _) if diff.text.is_empty() => nothing(
                "No text changed",
                "The text is the same on both sides.".to_owned(),
            ),
            (Body::Diff(_), Drawing::Diff(state)) => Diff::new(state)
                .header_visible(false)
                .border_0()
                .size_full()
                .into_any_element(),
            (_, Drawing::Raw(text)) => div()
                .id("diff-raw")
                .size_full()
                .overflow_y_scroll()
                .p_5()
                .child(ui::filled("As it came", ui::code(text.clone(), cx)))
                .into_any_element(),
            _ => div().into_any_element(),
        }
    }

    fn markdown(&self, text: &SharedString, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        let from = self.path.clone();
        div()
            .id("file-markdown")
            .size_full()
            .overflow_y_scroll()
            .child(
                div().px_6().py_5().max_w(px(860.)).child(
                    TextView::markdown("file-text", text.clone())
                        .selectable(true)
                        .on_link_click(move |link, _, _, cx| match target(&from, link) {
                            Some(path) => {
                                this.update(cx, |_, cx| cx.emit(Follow(path))).ok();
                            }
                            None if link.starts_with('#') => {}
                            None => cx.open_url(link),
                        }),
                ),
            )
            .into_any_element()
    }
}

impl Render for FileView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let gateway = self.shell.gateway.clone();
        gateway::keep_fresh(
            self,
            &gateway,
            |this| &mut this.body,
            |this| {
                let (project, path) = (this.project, this.path.clone());
                match this.shown {
                    Shown::File => Command::ReadDocument { project, path },
                    Shown::Change(area) => Command::GitDiff {
                        project,
                        path,
                        from: this.change().and_then(|change| change.from),
                        staged: area == Area::Staged,
                    },
                }
            },
            body,
            cx,
        );
        self.draw(window, cx);
        let choices = div()
            .flex()
            .items_center()
            .gap_2()
            .children(self.shown_choice(cx))
            .children(self.way_choice(cx))
            .child(self.menu());
        let renamed = matches!(self.shown, Shown::Change(_))
            .then(|| self.change()?.from)
            .flatten();
        let cut = matches!(&self.drawn, Some(Body::Diff(diff)) if diff.truncated);
        let stale = self.drawn.as_ref().and(self.body.failure.as_ref());
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(Colors::of(cx).canvas)
            .child(ui::page_header(
                IconName::File,
                self.path.clone(),
                choices,
                cx,
            ))
            .children(stale.map(|report| {
                div()
                    .p_3()
                    .child(ui::problem("The file could not be read again", report, cx))
            }))
            .children(renamed.map(|from| {
                let c = Colors::of(cx);
                let said = ui::small(format!("Was {from}"), cx);
                div()
                    .px_5()
                    .py_2()
                    .border_b_1()
                    .border_color(c.border_subtle)
                    .child(ui::marked("Was", said))
            }))
            .when(cut, |column| {
                let says = "Only the start is shown: the change is too long";
                let chip = ui::chip(says, Tone::Warning, cx);
                column.child(div().px_5().py_2().flex().child(ui::marked("Cut", chip)))
            })
            .child(div().flex_1().min_h_0().child(self.content(cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_leads_to_a_file_of_the_project() {
        let from = "docs/spec/graphs.md";
        let to = |link| target(from, link);
        assert_eq!(to("app.md").as_deref(), Some("docs/spec/app.md"));
        assert_eq!(to("./app.md#top").as_deref(), Some("docs/spec/app.md"));
        assert_eq!(to("../status.md").as_deref(), Some("docs/status.md"));
        assert_eq!(to("/README.md").as_deref(), Some("README.md"));
        assert_eq!(to("a:b/../c.md"), None);
        for outside in [
            "https://example.invalid/a",
            "//host/a",
            "../../../a",
            "#part",
        ] {
            assert_eq!(to(outside), None, "{outside}");
        }
    }

    #[test]
    fn a_file_is_highlighted_by_its_ending_or_its_name() {
        assert_eq!(language("src/main.rs"), "rs");
        assert_eq!(language("deep/Makefile"), "Makefile");
        assert_eq!(language("a.b/.gitignore"), ".gitignore");
    }
}
