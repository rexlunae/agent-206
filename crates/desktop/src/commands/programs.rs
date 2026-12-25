//! The folders whose programs agents' commands find, beside the system's.
use super::icon;
use crate::folders::FolderField;
use crate::forms::{self, Form, Saving};
use crate::pages::Shell;
use crate::ui;
use a206_core::{ErrorKind, ErrorReport, Settings};
use future_css_gpui::IconName;
use future_css_gpui::components::ButtonVariant;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Div, Window, div, px};
use std::path::Path;

pub fn card(shell: &Shell, cx: &App) -> Div {
    let gateway = shell.gateway.read(cx);
    let opened = shell.clone();
    let add = ui::button(
        "programs",
        "Add a folder…",
        ButtonVariant::Secondary,
        gateway.ready(),
        move |_, window, cx| open(&opened, window, cx),
    );
    let folders = &gateway.settings().program_directories;
    let mut list = div().flex().flex_col();
    if folders.is_empty() {
        list = list.child(ui::muted(
            "Commands find what is in /usr/bin and /bin. Add a folder, such as Homebrew’s, for more.",
            cx,
        ));
    }
    for folder in folders {
        list = list.child(row(shell, folder, cx));
    }
    ui::card_with("Programs commands can run", Some(add), list, cx)
}

fn row(shell: &Shell, folder: &Path, cx: &App) -> Div {
    let shown = folder.display().to_string();
    let selector = format!("programs:{shown}");
    let (gateway, folder) = (shell.gateway.clone(), folder.to_owned());
    let ready = gateway.read(cx).ready();
    div()
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .min_h(px(34.))
        .text_sm()
        .child(icon(&selector, IconName::Folder))
        .child(div().flex_1().min_w_0().truncate().child(shown.clone()))
        .child(ui::apart(
            selector.clone(),
            ui::button(
                format!("remove:{shown}"),
                "Remove",
                ButtonVariant::Ghost,
                ready,
                move |_, _, cx| {
                    gateway.update(cx, |gateway, cx| {
                        let change = |settings: &mut Settings| {
                            settings
                                .program_directories
                                .retain(|known| *known != folder);
                        };
                        gateway.save_settings(change, cx);
                    });
                },
            ),
        ))
}

fn open(shell: &Shell, window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx| ProgramsForm {
        shell: shell.clone(),
        folder: FolderField::new("/opt/homebrew", window, cx),
        saving: Saving::default(),
    });
    forms::open("Add a program folder", 520., form, window, cx);
}

struct ProgramsForm {
    shell: Shell,
    folder: FolderField,
    saving: Saving,
}

impl ProgramsForm {
    fn folder(&mut self) -> &mut FolderField {
        &mut self.folder
    }
}

impl Form for ProgramsForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        forms::lacking([(self.folder.is_there(cx), "a folder")])
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let folder = self.folder.path(cx);
        let gateway = self.shell.gateway.clone();
        let change = |settings: &mut Settings| {
            let folders = &mut settings.program_directories;
            if folders.contains(&folder) {
                return Err(ErrorReport::new(
                    ErrorKind::Conflict,
                    "this folder is on the list already",
                ));
            }
            folders.push(folder);
            Ok(())
        };
        let doing = "Adding the program folder";
        forms::save_settings(self, &gateway, doing, change, window, cx, |_, _, _| {});
    }
}

impl Render for ProgramsForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let gateway = self.shell.gateway.clone();
        forms::fields()
            .child(self.folder.field(
                "Its programs, and those in its bin folder, can be run but not changed. Not your home, a project or anything private.",
                &gateway,
                Self::folder,
                cx,
            ))
            .child(forms::footer(self, "Add", cx))
    }
}
