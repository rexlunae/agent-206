//! The form that adds to a project's notes.
use super::{FOLDER, MemoryPage, tool};
use crate::forms::{self, Form, Saving};
use crate::pages::Shell;
use a206_core::Id;
use a206_core::extension::Value;
use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, WeakEntity, Window};

/// Where a note goes unless the user says otherwise.
const USUAL: &str = "notes.md";

/// Open the form; the note goes to the file `shown`, if it is one of them.
pub fn open(
    shell: &Shell,
    project: Id,
    shown: Option<String>,
    page: WeakEntity<MemoryPage>,
    window: &mut Window,
    cx: &mut App,
) {
    let file = shown.as_deref().and_then(|path| path.strip_prefix(FOLDER));
    let file = file.unwrap_or(USUAL).to_owned();
    let shell = shell.clone();
    let form = cx.new(|cx| AddNote {
        shell,
        project,
        page,
        note: forms::text("", 6, window, cx),
        file: forms::line(file, USUAL, window, cx),
        saving: Saving::default(),
    });
    let note = form.read(cx).note.clone();
    forms::open("Add a note", 560., form, window, cx);
    note.update(cx, |note, cx| note.focus(window, cx));
}

struct AddNote {
    shell: Shell,
    project: Id,
    page: WeakEntity<MemoryPage>,
    note: Entity<TextareaState>,
    file: Entity<InputState>,
    saving: Saving,
}

/// The path of the note file the user calls `written`.
fn path(written: &str) -> Option<String> {
    let name = written.strip_prefix(FOLDER).unwrap_or(written);
    let ending = if name.ends_with(".md") { "" } else { ".md" };
    (!name.is_empty()).then(|| format!("{FOLDER}{name}{ending}"))
}

impl Form for AddNote {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        forms::lacking([
            (!forms::written_text(&self.note, cx).is_empty(), "a note"),
            (!forms::written(&self.file, cx).is_empty(), "a file"),
        ])
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = path(&forms::written(&self.file, cx)) else {
            return;
        };
        let args = [
            ("path", Value::Str(path.clone())),
            ("text", Value::Str(forms::whole_text(&self.note, cx))),
        ];
        let command = tool(self.project, "memory_save", args);
        let gateway = self.shell.gateway.clone();
        let doing = "Adding a note";
        forms::save(self, &gateway, doing, command, window, cx, |form, _, cx| {
            form.page.update(cx, |page, cx| page.added(path, cx)).ok();
        });
    }
}

impl Render for AddNote {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let hint = "In the project’s memory folder. A file that exists gets the note at its end.";
        forms::fields()
            .child(forms::text_field("Note", None, &self.note, cx))
            .child(forms::line_field("File", Some(hint), &self.file, cx))
            .child(forms::footer(self, "Add note", cx))
    }
}

#[cfg(test)]
mod tests {
    use super::path;

    #[test]
    fn a_note_is_saved_in_the_memory_folder_as_markdown() {
        let name = a206_core::Id::new_v4().simple().to_string();
        let expected = Some(format!("memory/{name}.md"));
        for written in [
            name.clone(),
            format!("{name}.md"),
            format!("memory/{name}"),
            format!("memory/{name}.md"),
        ] {
            assert_eq!(path(&written), expected, "{written}");
        }
        assert_eq!(path(""), None);
        assert_eq!(path("memory/"), None);
    }
}
