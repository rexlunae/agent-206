//! Projects: a card for each, leading to its board, coordinator and memory,
//! and the form for a new one.
use super::Pages;
use crate::folders;
use crate::forms::{self, Form, Saving};
use crate::gateway::Gateway;
use crate::places::Place;
use crate::ui::{self, Colors, Tone};
use a206_core::{Command, Project, Snapshot};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, EmptyState, Icon, IconSize};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Entity, FontWeight, SharedString, Window, div, px};
use std::path::{Path, PathBuf};

pub fn render(pages: &Pages, cx: &mut Context<Pages>) -> impl IntoElement + use<> {
    let gateway = pages.shell.gateway.read(cx);
    let snapshot = gateway.snapshot.clone();
    let ready = gateway.ready();
    let new_project = |cx: &mut Context<Pages>| {
        ui::button(
            "projects",
            "New project",
            ButtonVariant::Primary,
            ready,
            cx.listener(|pages, _, window, cx| {
                open_form(pages.shell.gateway.clone(), window, cx);
            }),
        )
    };
    let body = if snapshot.projects.is_empty() {
        EmptyState::new("projects-empty", "No projects yet")
            .icon(IconName::Folder)
            .description("A project is a folder agents work in, with its own board and memory.")
            .action(new_project(cx))
            .into_any_element()
    } else {
        let cards: Vec<_> = snapshot
            .projects
            .iter()
            .map(|project| card(project, &snapshot, cx))
            .collect();
        div()
            .flex()
            .flex_wrap()
            .gap_4()
            .children(cards)
            .into_any_element()
    };
    let actions = div().when(!snapshot.projects.is_empty(), |actions| {
        actions.child(new_project(cx))
    });
    ui::page(
        "projects-page",
        IconName::Folder,
        "Projects",
        actions,
        body,
        cx,
    )
}

fn card(project: &Project, snapshot: &Snapshot, cx: &mut Context<Pages>) -> AnyElement {
    let c = Colors::of(cx);
    let id = project.id;
    let within = |thread: &&a206_core::Thread| thread.project == Some(id);
    let threads = snapshot.threads.iter().filter(within);
    let conversations = threads.clone().filter(|t| t.parent.is_none()).count();
    let running = threads.filter(|t| t.state.is_active()).count();
    let agents = snapshot.staffing.iter().filter(|s| s.project == id).count();
    let to = |label: &'static str, place: Place, variant, cx: &mut Context<Pages>| {
        ui::button(
            id,
            label,
            variant,
            true,
            cx.listener(move |pages, _, window, cx| pages.shell.go(place, window, cx)),
        )
    };
    div()
        .w(px(380.))
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .rounded_lg()
        .border_1()
        .border_color(c.card_border)
        .bg(c.card)
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    Icon::new(
                        SharedString::from(format!("project-icon-{id}")),
                        IconName::Folder,
                    )
                    .size(IconSize::Md)
                    .color(c.accent_text)
                    .decorative(),
                )
                .child(ui::clipped(project.name.clone()).font_weight(FontWeight::SEMIBOLD))
                .when(running > 0, |row| {
                    row.child(ui::status_pill(
                        format!("{running} running"),
                        Tone::Info,
                        cx,
                    ))
                }),
        )
        .child(ui::small(project.root.clone(), cx).truncate())
        .child(
            div()
                .flex()
                .gap_2()
                .child(ui::chip(
                    ui::count(agents, "agent", "agents"),
                    if agents > 0 {
                        Tone::Success
                    } else {
                        Tone::Neutral
                    },
                    cx,
                ))
                .child(ui::chip(
                    ui::count(conversations, "conversation", "conversations"),
                    Tone::Neutral,
                    cx,
                )),
        )
        .child(
            div()
                .flex()
                .gap_2()
                .child(to(
                    "Work board",
                    Place::Work(Some(id)),
                    ButtonVariant::Primary,
                    cx,
                ))
                .child(to(
                    "Coordinator",
                    Place::Chat(Some(project.manager)),
                    ButtonVariant::Secondary,
                    cx,
                ))
                .child(to(
                    "Files",
                    Place::Files(Some(id)),
                    ButtonVariant::Secondary,
                    cx,
                ))
                .child(to(
                    "Memory",
                    Place::Memory(Some(id)),
                    ButtonVariant::Secondary,
                    cx,
                )),
        )
        .into_any_element()
}

fn open_form(gateway: Entity<Gateway>, window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx| NewProject::new(gateway, window, cx));
    forms::open("New project", 520., form, window, cx);
}

struct NewProject {
    gateway: Entity<Gateway>,
    folder: Entity<InputState>,
    /// The folder a picker chose, sent exactly as chosen until the field is
    /// typed in.
    picked: Option<PathBuf>,
    name: Entity<InputState>,
    /// The name taken from the folder, which follows it until the user
    /// writes another.
    suggested: String,
    saving: Saving,
}

impl NewProject {
    fn new(gateway: Entity<Gateway>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let folder = forms::line("", "~/projects/new-project", window, cx);
        cx.subscribe_in(
            &folder,
            window,
            |form, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    let typed = forms::written(&form.folder, cx);
                    if form.picked.as_ref().map(|p| p.display().to_string()) != Some(typed.clone())
                    {
                        form.picked = None;
                        form.suggest(Path::new(&typed), window, cx);
                    }
                }
            },
        )
        .detach();
        folder.update(cx, |folder, cx| folder.focus(window, cx));
        Self {
            gateway,
            folder,
            picked: None,
            name: forms::line("", "", window, cx),
            suggested: String::new(),
            saving: Saving::default(),
        }
    }

    /// Name the project after `folder`, unless the user named it.
    fn suggest(&mut self, folder: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if forms::written(&self.name, cx) != self.suggested {
            return;
        }
        let name = folder
            .file_name()
            .map(|name| name.to_string_lossy().trim().to_owned())
            .unwrap_or_default();
        self.suggested.clone_from(&name);
        self.name
            .update(cx, |field, cx| field.set_value(name, window, cx));
    }

    fn choose(&mut self, folder: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.suggest(&folder, window, cx);
        let shown = folder.display().to_string();
        self.picked = Some(folder);
        self.folder
            .update(cx, |field, cx| field.set_value(shown, window, cx));
        cx.notify();
    }

    fn root(&self, cx: &App) -> PathBuf {
        self.picked
            .clone()
            .unwrap_or_else(|| PathBuf::from(forms::written(&self.folder, cx)))
    }
}

impl Form for NewProject {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        let root = self.root(cx);
        forms::lacking([
            // Paths travel as text.
            (
                !root.as_os_str().is_empty() && root.to_str().is_some(),
                "a folder",
            ),
            (!forms::written(&self.name, cx).is_empty(), "a name"),
        ])
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (name, root) = (forms::written(&self.name, cx), self.root(cx));
        let command = Command::CreateProject {
            name,
            root,
            create: true,
        };
        let gateway = self.gateway.clone();
        forms::save(
            self,
            &gateway,
            "Creating the project",
            command,
            window,
            cx,
            |_, _, _| {},
        );
    }
}

impl Render for NewProject {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = self.root(cx);
        let sendable = root.to_str().is_some();
        let choose = ui::button(
            "project",
            "Choose…",
            ButtonVariant::Secondary,
            true,
            cx.listener(|form, _, window, cx| {
                let root = form.root(cx);
                let start = (!root.as_os_str().is_empty()).then_some(root);
                let this = cx.entity().downgrade();
                folders::choose(
                    &form.gateway.clone(),
                    start,
                    window,
                    cx,
                    move |folder, window, cx| {
                        this.update(cx, |form, cx| form.choose(folder, window, cx))
                            .ok();
                    },
                );
            }),
        );
        forms::fields()
            .child(forms::field(
                "Folder",
                Some("On the gateway’s computer. It is made if it does not exist."),
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(ui::filled(
                        "Folder",
                        Input::new(&self.folder).aria_label("Folder"),
                    ))
                    .child(choose),
                cx,
            ))
            .when(!sendable, |fields| {
                fields.child(ui::small(
                    "This folder’s name cannot be sent as text. Rename it or choose another.",
                    cx,
                ))
            })
            .child(forms::line_field("Name", None, &self.name, cx))
            .child(forms::footer(self, "Create project", cx))
    }
}
