//! A conversation's details, in a dialog: its model and mode, how it asks
//! before acting, what it used, the instructions it read, and the actions
//! that change the whole conversation.
use crate::chat::composer::short;
use crate::gateway::Gateway;
use crate::ui::{self, Colors};
use a206_core::{ApprovalMode, Command, Id, Thread};
use future_css_gpui::components::{Button, ButtonSize, ButtonVariant};
use gpui_kit::component::Sizable;
use gpui_kit::component::WindowExt;
use gpui_kit::component::button::Button as KitButton;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, SharedString, Window, div};

/// Open the details of conversation `id`.
pub fn open(gateway: Entity<Gateway>, id: Id, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| Details::new(gateway, id, window, cx));
    let title = view.read(cx).title.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let renamed = view.clone();
        dialog
            .title("Conversation details")
            .w(gpui_kit::px(560.))
            // Enter in the title field.
            .on_ok(move |_, _, cx| {
                renamed.update(cx, |details, cx| details.rename(cx));
                true
            })
            .child(view.clone())
    });
    title.update(cx, |title, cx| title.focus(window, cx));
}

struct Details {
    gateway: Entity<Gateway>,
    id: Id,
    title: Entity<InputState>,
}

impl Details {
    fn new(gateway: Entity<Gateway>, id: Id, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let current = gateway
            .read(cx)
            .snapshot
            .thread(id)
            .map(|t| t.title.clone())
            .unwrap_or_default();
        let title = cx.new(|cx| InputState::new(window, cx).default_value(current));
        cx.observe(&gateway, |_, _, cx| cx.notify()).detach();
        Self { gateway, id, title }
    }

    fn rename(&mut self, cx: &mut Context<Self>) {
        let title = self.title.read(cx).value().trim().to_owned();
        if title.is_empty() {
            return;
        }
        let id = self.id;
        self.gateway.update(cx, |gateway, cx| {
            gateway.send(
                "Renaming the conversation",
                Command::RenameThread { id, title },
                cx,
            );
        });
    }

    fn approval_menu(&self, thread: &Thread) -> gpui_kit::AnyElement {
        let current = thread.approval_mode;
        let thread_id = thread.id;
        let gateway = self.gateway.clone();
        KitButton::new("approval-mode")
            .outline()
            .small()
            .label(current.label())
            .dropdown_menu(move |mut menu, _, _| {
                for mode in ApprovalMode::ALL {
                    let gateway = gateway.clone();
                    menu = menu.item(
                        PopupMenuItem::new(mode.label())
                            .checked(mode == current)
                            .on_click(move |_, _, cx| {
                                gateway.update(cx, |gateway, cx| {
                                    gateway.send(
                                        "Changing when it asks",
                                        Command::SetApprovalMode {
                                            thread: thread_id,
                                            mode,
                                        },
                                        cx,
                                    );
                                });
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }
}

impl Render for Details {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::of(cx);
        let gateway = self.gateway.read(cx);
        let Some(thread) = gateway
            .snapshot
            .thread(self.id)
            .map(crate::chat::conversation::without_messages)
        else {
            return div().child(ui::muted("This conversation is gone.", cx));
        };
        let model = thread
            .model
            .as_ref()
            .map(|key| crate::chat::composer::model_label(key, &gateway.snapshot))
            .unwrap_or_else(|| "None chosen".to_owned());
        let context = crate::chat::composer::context_words(&thread, &gateway.snapshot)
            .unwrap_or_else(|| "Unknown".to_owned());
        let total = &thread.usage_total;
        let tokens = format!(
            "{} in · {} out{}",
            short(total.input_tokens.sum),
            short(total.output_tokens.sum),
            if total.incomplete > 0 {
                " (some requests unreported)"
            } else {
                ""
            }
        );
        let cost = thread
            .run_usage
            .as_ref()
            .and_then(|u| u.cost)
            .map(|cost| format!("${cost:.4}"))
            .unwrap_or_else(|| "Unknown".to_owned());
        let project = thread
            .project
            .and_then(|p| gateway.snapshot.projects.iter().find(|x| x.id == p))
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "None".to_owned());
        let id = self.id;
        let title = thread.title.clone();
        let instructions: Vec<String> = thread
            .instructions
            .iter()
            .map(|file| format!("{} ({:?})", file.path, file.status))
            .collect();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(ui::field_row(
                "Title",
                div()
                    .w_full()
                    .flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.title)))
                    .child(
                        Button::new("rename", "Rename")
                            .variant(ButtonVariant::Secondary)
                            .size(ButtonSize::Sm)
                            .on_click(cx.listener(|this, _, _, cx| this.rename(cx))),
                    ),
                cx,
            ))
            .child(ui::field_row("Model", SharedString::from(model), cx))
            .child(ui::field_row("Mode", thread.mode.label(), cx))
            .child(ui::field_row("Approvals", self.approval_menu(&thread), cx))
            .child(ui::field_row("Project", SharedString::from(project), cx))
            .child(ui::field_row("Context", SharedString::from(context), cx))
            .child(ui::field_row("Tokens used", SharedString::from(tokens), cx))
            .child(ui::field_row("Last run cost", SharedString::from(cost), cx))
            .when(!instructions.is_empty(), |column| {
                column.child(ui::field_row(
                    "Instructions read",
                    div().flex().flex_col().children(
                        instructions
                            .into_iter()
                            .map(|line| div().text_xs().child(line)),
                    ),
                    cx,
                ))
            })
            .child(div().h(gpui_kit::px(1.)).bg(c.border_subtle))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("compact", "Compact now")
                            .variant(ButtonVariant::Secondary)
                            .size(ButtonSize::Sm)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.gateway.update(cx, |gateway, cx| {
                                    gateway.send(
                                        "Compacting",
                                        Command::CompactThread { thread: id },
                                        cx,
                                    );
                                });
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("delete-conversation", "Delete")
                            .variant(ButtonVariant::Danger)
                            .size(ButtonSize::Sm)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let gateway = this.gateway.clone();
                                ui::confirm(
                                    format!("Delete \u{201c}{title}\u{201d}?"),
                                    "Its messages are deleted for good.",
                                    "Delete",
                                    window,
                                    cx,
                                    move |window, cx| {
                                        gateway.update(cx, |gateway, cx| {
                                            gateway.send(
                                                "Deleting the conversation",
                                                Command::DeleteThread { thread: id },
                                                cx,
                                            );
                                        });
                                        // The details go with it; the
                                        // question closes by itself.
                                        window.close_all_dialogs(cx);
                                    },
                                );
                            })),
                    ),
            )
    }
}
