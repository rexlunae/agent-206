//! Projects: a card for each, leading to its board, coordinator and memory,
//! and the form for a new one.
use super::Pages;
use crate::folders::FolderField;
use crate::forms::{self, Form, Saving};
use crate::pages::Shell;
use crate::places::Place;
use crate::trust;
use crate::ui::{self, Colors, Tone};
use a206_core::{Command, Project, Reply, Snapshot};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, EmptyState, Icon, IconSize};
use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Entity, FontWeight, SharedString, Window, div, px};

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
                open_form(&pages.shell, window, cx);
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
            .map(|project| card(&pages.shell, project, &snapshot, cx))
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

fn card(
    shell: &Shell,
    project: &Project,
    snapshot: &Snapshot,
    cx: &mut Context<Pages>,
) -> AnyElement {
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
                .items_center()
                .gap_2()
                // As tall with a button as without.
                .min_h(px(32.))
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
                ))
                .when(!trust::trusted(snapshot, project), |row| {
                    row.child(ui::chip("Restricted", Tone::Warning, cx))
                        .child(trust::button(shell, project, cx))
                }),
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

/// Open the form for a new project.
pub fn open_form(shell: &Shell, window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx| NewProject::new(shell.clone(), window, cx));
    forms::open("New project", 520., form, window, cx);
}

struct NewProject {
    shell: Shell,
    folder: FolderField,
    name: Entity<InputState>,
    /// The name taken from the folder, which follows it until the user
    /// writes another.
    suggested: String,
    trusted: bool,
    saving: Saving,
}

impl NewProject {
    fn new(shell: Shell, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let folder = FolderField::new("~/projects/new-project", window, cx);
        cx.observe_in(&folder.written, window, |form, _, window, cx| {
            form.suggest(window, cx);
        })
        .detach();
        Self {
            shell,
            folder,
            name: forms::line("", "", window, cx),
            suggested: String::new(),
            trusted: false,
            saving: Saving::default(),
        }
    }

    fn folder(&mut self) -> &mut FolderField {
        &mut self.folder
    }

    /// Name the project after its folder, unless the user named it.
    fn suggest(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let folder = self.folder.path(cx);
        let name = folder
            .file_name()
            .map(|name| name.to_string_lossy().trim().to_owned())
            .unwrap_or_default();
        if name == self.suggested || forms::written(&self.name, cx) != self.suggested {
            return;
        }
        self.suggested.clone_from(&name);
        self.name
            .update(cx, |field, cx| field.set_value(name, window, cx));
    }
}

impl Form for NewProject {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        forms::lacking([
            (self.folder.is_there(cx), "a folder"),
            (!forms::written(&self.name, cx).is_empty(), "a name"),
        ])
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let command = Command::CreateProject {
            name: forms::written(&self.name, cx),
            root: self.folder.path(cx),
            create: true,
        };
        let gateway = self.shell.gateway.clone();
        forms::save(
            self,
            &gateway,
            "Creating the project",
            command,
            window,
            cx,
            |form, reply, cx| {
                let Reply::Project(project) = reply else {
                    return;
                };
                if form.trusted {
                    let shell = form.shell.clone();
                    // Once the gateway is free of this answer.
                    cx.defer(move |cx| trust::set(&shell, &project.root, true, cx));
                }
            },
        );
    }
}

impl Render for NewProject {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let trusts = ui::check("Trust this folder", self.trusted, move |trusted, _, cx| {
            this.update(cx, |form, cx| {
                form.trusted = *trusted;
                cx.notify();
            })
            .ok();
        });
        let gateway = self.shell.gateway.clone();
        forms::fields()
            .child(self.folder.field(
                "On the gateway’s computer. It is made if it does not exist.",
                &gateway,
                Self::folder,
                cx,
            ))
            .child(forms::line_field("Name", None, &self.name, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(trusts)
                    .child(ui::small(trust::TURNS_ON, cx).pl(px(24.))),
            )
            // ENV-005: a project's folder is the user's own.
            .children(gateway.read(cx).is_sealed().then(|| {
                ui::small(
                    "The environment does not encrypt the folder: other programs can read it.",
                    cx,
                )
                .debug_selector(|| "folder-not-sealed".to_owned())
            }))
            .child(forms::footer(self, "Create project", cx))
    }
}
