//! Which projects the user trusts. In any other, agents read and edit files
//! but run nothing the folder brings along (AUTH-039).
use crate::commands::icon;
use crate::pages::Shell;
use crate::ui::{self, Colors};
use a206_core::{Command, Project, Snapshot, trust};
use future_css_gpui::IconName;
use future_css_gpui::components::ButtonVariant;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Div, SharedString, Window, div};
use std::collections::BTreeMap;

/// What trust turns on, for a sentence about a project.
pub const TURNS_ON: &str = "Agents can then run commands there, and use the skills, MCP servers and instructions its folder brings along.";

pub fn trusted(snapshot: &Snapshot, project: &Project) -> bool {
    trust::is_project_trusted(&snapshot.settings.trusted_workspaces, project)
}

/// Ask whether to trust the folder at `path`, known as `name`.
pub fn ask(shell: &Shell, name: &str, path: &str, window: &mut Window, cx: &mut App) {
    let (shell, path) = (shell.clone(), path.to_owned());
    ui::confirm(
        format!("Trust {name}?"),
        format!("{TURNS_ON} Only trust a folder whose contents you know."),
        "Trust",
        window,
        cx,
        move |_, cx| set(&shell, &path, true, cx),
    );
}

/// The button that asks whether to trust the folder of `project`.
pub fn button(shell: &Shell, project: &Project, cx: &App) -> AnyElement {
    let (ready, shell) = (shell.gateway.read(cx).ready(), shell.clone());
    let (name, root) = (project.name.clone(), project.root.clone());
    ui::button(
        format!("trust-{}", project.id),
        "Trust…",
        ButtonVariant::Ghost,
        ready,
        move |_, window, cx| ask(&shell, &name, &root, window, cx),
    )
}

/// That agents in `project` can run nothing, for a conversation there.
pub fn banner(shell: &Shell, project: &Project, cx: &App) -> Div {
    let c = Colors::of(cx);
    div()
        .mx_6()
        .mt_2()
        .px_3()
        .py_1()
        .flex()
        .items_center()
        .gap_2()
        .rounded_md()
        .bg(c.subtle)
        .text_sm()
        .child(icon("restricted", IconName::Lock))
        .child(div().flex_1().min_w_0().child(format!(
            "{} is restricted: agents there run no commands.",
            project.name
        )))
        .child(button(shell, project, cx))
}

/// Trust the folder at `path`, or stop.
pub fn set(shell: &Shell, path: &str, trusted: bool, cx: &mut App) {
    let doing = if trusted {
        "Trusting the folder"
    } else {
        "Restricting the folder"
    };
    let command = Command::SetWorkspaceTrust {
        path: path.to_owned(),
        trusted,
        note: None,
    };
    shell.send(doing, command, cx);
}

/// The projects and every other folder the user trusts, by path.
fn folders(snapshot: &Snapshot) -> BTreeMap<&str, (Option<&str>, bool)> {
    let ledger = &snapshot.settings.trusted_workspaces;
    let known = |path: &str| snapshot.projects.iter().any(|known| known.root == path);
    let mut folders: BTreeMap<_, _> = ledger
        .iter()
        .filter(|(path, record)| record.trusted || known(path))
        .map(|(path, record)| (path.as_str(), (None, record.trusted)))
        .collect();
    for project in &snapshot.projects {
        let folder = folders
            .entry(project.root.as_str())
            .or_insert((None, false));
        folder.0 = Some(project.name.as_str());
    }
    folders
}

pub fn card(shell: &Shell, cx: &App) -> Div {
    let gateway = shell.gateway.read(cx);
    let mut list = div().flex().flex_col();
    let folders = folders(&gateway.snapshot);
    if folders.is_empty() {
        list = list.child(ui::muted("No projects yet.", cx));
    }
    for (path, (name, trusted)) in folders {
        list = list.child(row(shell, path, name, trusted, cx));
    }
    let body = div()
        .flex()
        .flex_col()
        .gap_2()
        .child(ui::small(
            "Only in a trusted one do agents run commands, or use the skills, MCP servers and instructions in its folder.",
            cx,
        ))
        .child(list);
    ui::card_with("Trusted projects", None, body, cx)
}

fn row(shell: &Shell, path: &str, name: Option<&str>, trusted: bool, cx: &App) -> Div {
    let selector = format!("trust:{path}");
    // A folder without a project goes by its last part.
    let known = name.map_or_else(
        || path.rsplit('/').next().unwrap_or(path).to_owned(),
        str::to_owned,
    );
    let (shell, place, title) = (shell.clone(), path.to_owned(), known.clone());
    let ready = shell.gateway.read(cx).ready();
    let switch = ui::switch(
        format!("Trust {known}"),
        trusted,
        ready,
        move |on, window, cx| {
            if *on {
                ask(&shell, &title, &place, window, cx);
            } else {
                set(&shell, &place, false, cx);
            }
        },
    );
    div()
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .min_h(gpui_kit::px(34.))
        .text_sm()
        .child(icon(&selector, IconName::Folder))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(SharedString::from(known)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(ui::small(path.to_owned(), cx).truncate()),
        )
        .child(ui::apart(selector, switch))
}
