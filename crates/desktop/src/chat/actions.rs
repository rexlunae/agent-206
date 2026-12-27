//! What can be done to a whole conversation, in one menu that opens from its
//! row in the list and from its header.
use crate::forms::{self, Form, Saving};
use crate::helpers;
use crate::pages::Shell;
use crate::schedules::schedule_message;
use crate::ui;
use a206_core::threads::Clearable;
use a206_core::{Command, Id, Thread, words};
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::WindowExt;
use gpui_kit::component::input::InputState;
use gpui_kit::component::menu::PopupMenu;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, ClickEvent, Context, Entity, SharedString, Window, div};
use std::collections::BTreeSet;

/// The button that continues `thread`, where a lock stopped it, while what
/// answers there is `settled`: not when the user is changing it.
pub fn continues(
    shell: &Shell,
    thread: &Thread,
    settled: impl Fn(&App) -> bool + 'static,
    cx: &App,
) -> Option<AnyElement> {
    let (id, ready) = (thread.id, shell.gateway.read(cx).ready() && settled(cx));
    let shell = shell.clone();
    let send = move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
        if !settled(cx) {
            return;
        }
        let command = Command::Send {
            thread: id,
            text: words::CONTINUE.to_owned(),
            attachments: vec![],
            images: vec![],
        };
        shell.send("Continuing the conversation", command, cx);
    };
    let button = || ui::button(id, "Continue", ButtonVariant::Secondary, ready, send);
    words::continuable(thread).then(button)
}

/// Add what can be done to conversation `id` to `menu`.
pub fn menu(menu: PopupMenu, shell: &Shell, id: Id, cx: &App) -> PopupMenu {
    let gateway = shell.gateway.read(cx);
    let Some(thread) = gateway.snapshot.thread(id) else {
        return menu;
    };
    let pinned = gateway.settings().pinned_threads.contains(&id);
    let (starred, archived) = (thread.annotations.starred, thread.annotations.archived);
    let item = |label: &'static str, act: fn(&Shell, Id, &mut Window, &mut App)| {
        let shell = shell.clone();
        ui::menu_item(label).on_click(move |_, window, cx| act(&shell, id, window, cx))
    };
    menu.item(item(
        if pinned { "Unpin" } else { "Pin" },
        |shell, id, _, cx| {
            pin(shell, id, cx);
        },
    ))
    .item(if starred {
        item("Remove star", |shell, id, _, cx| star(shell, id, false, cx))
    } else {
        item("Star", |shell, id, _, cx| star(shell, id, true, cx))
    })
    .item(item("Group and tags…", organize))
    .item(item("Fork", |shell, id, window, cx| {
        fork(shell, id, None, window, cx);
    }))
    .item(item("Schedule a message…", |shell, id, window, cx| {
        schedule_message(shell, Some(id), window, cx);
    }))
    .when(helpers::may_start(thread), |menu| {
        menu.item(item("Start a helper…", helpers::start::open))
    })
    .item(item("Details…", crate::details::open))
    .separator()
    .item(if archived {
        item("Take out of the archive", |shell, id, _, cx| {
            archive(shell, id, false, cx);
        })
    } else {
        item("Archive", |shell, id, _, cx| archive(shell, id, true, cx))
    })
    .item(item("Delete…", |shell, id, window, cx| {
        delete(shell, id, window, cx);
    }))
}

/// Pin conversation `id` to the top of the list, or take it down.
pub fn pin(shell: &Shell, id: Id, cx: &mut App) {
    shell.gateway.update(cx, |gateway, cx| {
        gateway.save_settings(
            |settings| {
                let pinned = &mut settings.pinned_threads;
                match pinned.iter().position(|thread| *thread == id) {
                    Some(at) => {
                        pinned.remove(at);
                    }
                    None => pinned.push(id),
                }
            },
            cx,
        );
    });
}

fn star(shell: &Shell, id: Id, starred: bool, cx: &mut App) {
    let command = Command::UpdateThreadAnnotations {
        thread: id,
        title: None,
        archived: None,
        starred: Some(starred),
        tags: None,
        group_id: Clearable::Unchanged,
    };
    shell.send("Starring the conversation", command, cx);
}

pub fn archive(shell: &Shell, id: Id, archived: bool, cx: &mut App) {
    let command = Command::UpdateThreadAnnotations {
        thread: id,
        title: None,
        archived: Some(archived),
        starred: None,
        tags: None,
        group_id: Clearable::Unchanged,
    };
    shell.send("Archiving the conversation", command, cx);
}

/// Copy conversation `id` up to and including `message`, or whole, and open
/// the copy.
pub fn fork(shell: &Shell, id: Id, message: Option<Id>, window: &mut Window, cx: &mut App) {
    let command = Command::ForkThread {
        source: id,
        up_to_message: message,
        title: None,
        mode: None,
        cwd: None,
    };
    shell.start("Forking the conversation", command, window, cx);
}

/// Delete conversation `id` once the user confirms it, and close whatever
/// dialog shows it.
pub fn delete(shell: &Shell, id: Id, window: &mut Window, cx: &mut App) {
    let title = shell
        .gateway
        .read(cx)
        .snapshot
        .thread(id)
        .map(|thread| thread.title.clone())
        .unwrap_or_default();
    let shell = shell.clone();
    ui::confirm(
        format!("Delete “{title}”?"),
        "Its messages are deleted for good.",
        "Delete",
        window,
        cx,
        move |window, cx| {
            let command = Command::DeleteThread { thread: id };
            shell.send("Deleting the conversation", command, cx);
            // The question closes by itself.
            window.close_all_dialogs(cx);
        },
    );
}

/// Ask for the group and the tags of conversation `id`.
pub fn organize(shell: &Shell, id: Id, window: &mut Window, cx: &mut App) {
    let snapshot = shell.gateway.read(cx).snapshot.clone();
    let Some(thread) = snapshot.thread(id) else {
        return;
    };
    let annotations = thread.annotations.clone();
    let others = || snapshot.threads.iter().map(|thread| &thread.annotations);
    let groups: BTreeSet<String> = others().filter_map(|of| of.group_id.clone()).collect();
    let tags: BTreeSet<String> = others().flat_map(|of| of.tags.clone()).collect();
    let shell = shell.clone();
    let form = cx.new(|cx| Organize {
        shell,
        id,
        group: forms::line(annotations.group_id.unwrap_or_default(), "None", window, cx),
        had: annotations.tags.clone(),
        tags: annotations.tags,
        adding: forms::line("", "Add tags", window, cx),
        groups,
        known: tags,
        saving: Saving::default(),
    });
    forms::open("Group and tags", 460., form, window, cx);
}

struct Organize {
    shell: Shell,
    id: Id,
    group: Entity<InputState>,
    /// The tags it had when this opened, those it is to have, and the field
    /// for more of them. A tag may hold a comma, so they are never joined.
    had: Vec<String>,
    tags: Vec<String>,
    adding: Entity<InputState>,
    /// Every group and tag in use, to pick from.
    groups: BTreeSet<String>,
    known: BTreeSet<String>,
    saving: Saving,
}

/// `tags` and those `written` with commas between them, each once.
fn with(tags: &[String], written: &str) -> Vec<String> {
    let mut tags = tags.to_vec();
    for tag in written.split(',').map(str::trim) {
        if !tag.is_empty() && !tags.iter().any(|known| known == tag) {
            tags.push(tag.to_owned());
        }
    }
    tags
}

impl Organize {
    /// The tags it is to have, with those just written.
    fn chosen(&self, cx: &App) -> Vec<String> {
        with(&self.tags, &forms::written(&self.adding, cx))
    }

    /// A button for each tag chosen, which takes it off.
    fn taken(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if self.tags.is_empty() {
            return None;
        }
        let buttons: Vec<_> = self
            .tags
            .iter()
            .map(|tag| {
                let marked = format!("untag:{tag}");
                let tag = tag.clone();
                ui::marked(
                    marked.clone(),
                    future_css_gpui::components::Button::new(
                        SharedString::from(marked),
                        SharedString::from(format!("{tag}  ✕")),
                    )
                    .variant(ButtonVariant::Secondary)
                    .size(future_css_gpui::components::ButtonSize::Sm)
                    .on_click(cx.listener(move |form, _, _, cx| {
                        form.tags.retain(|known| *known != tag);
                        cx.notify();
                    })),
                )
            })
            .collect();
        Some(div().flex().flex_wrap().gap_1p5().children(buttons))
    }

    /// A button for each of `names` that does `pick` with it.
    fn picks(
        &self,
        kind: &'static str,
        names: Vec<String>,
        pick: fn(&mut Self, &str, &mut Window, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        if names.is_empty() {
            return None;
        }
        let buttons: Vec<_> = names
            .into_iter()
            .map(|name| {
                let label = SharedString::from(name.clone());
                let marked = format!("{kind}:{name}");
                ui::marked(
                    marked.clone(),
                    future_css_gpui::components::Button::new(SharedString::from(marked), label)
                        .variant(ButtonVariant::Subtle)
                        .size(future_css_gpui::components::ButtonSize::Sm)
                        .on_click(cx.listener(move |form, _, window, cx| {
                            pick(form, &name, window, cx);
                        })),
                )
            })
            .collect();
        Some(div().flex().flex_wrap().gap_1p5().children(buttons))
    }
}

impl Form for Organize {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let group = forms::written(&self.group, cx);
        let tags = self.chosen(cx);
        let command = Command::UpdateThreadAnnotations {
            thread: self.id,
            title: None,
            archived: None,
            starred: None,
            tags: (tags != self.had).then_some(tags),
            group_id: if group.is_empty() {
                Clearable::Clear
            } else {
                Clearable::Set(group)
            },
        };
        let gateway = self.shell.gateway.clone();
        forms::save(
            self,
            &gateway,
            "Saving the group and tags",
            command,
            window,
            cx,
            |_, _, _| {},
        );
    }
}

impl Render for Organize {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let group = forms::written(&self.group, cx);
        let groups = self.groups.iter().filter(|name| **name != group);
        let groups = self.picks(
            "group",
            groups.cloned().collect(),
            |form, name, window, cx| {
                form.group
                    .update(cx, |field, cx| field.set_value(name.to_owned(), window, cx));
            },
            cx,
        );
        let chosen = self.chosen(cx);
        let tags = self.known.iter().filter(|tag| !chosen.contains(tag));
        let tags = self.picks(
            "tag",
            tags.cloned().collect(),
            |form, name, _, cx| {
                form.tags.push(name.to_owned());
                cx.notify();
            },
            cx,
        );
        forms::fields()
            .child(forms::line_field("Group", None, &self.group, cx).children(groups))
            .child(
                forms::line_field("Tags", Some("With commas between them"), &self.adding, cx)
                    .children(self.taken(cx))
                    .children(tags),
            )
            .child(forms::footer(self, "Save", cx))
    }
}

#[cfg(test)]
mod tests {
    use super::with;

    #[test]
    fn tags_are_told_apart_by_commas_as_they_are_written() {
        assert_eq!(
            with(&[], " ui, release notes ,,ui,"),
            ["ui", "release notes"]
        );
        let had = ["design, review".to_owned()];
        assert_eq!(with(&had, " , "), had);
        assert_eq!(with(&had, "ui"), ["design, review", "ui"]);
    }
}
