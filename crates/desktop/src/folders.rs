//! Choosing a folder on the gateway's computer: with the system's own picker
//! when that is this computer, and by listing the gateway's folders otherwise.
use crate::forms;
use crate::gateway::{self, Gateway};
use crate::ui::{self, Colors, Pressable as _};
use a206_core::browse::FolderListing;
use a206_core::{Command, ErrorReport, Reply};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, Icon, IconSize};
use gpui_kit::component::WindowExt;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, ClickEvent, Context, Entity, PathPromptOptions, SharedString, Window, div, px,
};
use std::path::PathBuf;
use std::rc::Rc;

type Chosen = Rc<dyn Fn(PathBuf, &mut Window, &mut App)>;

/// Ask the user for a folder, starting in `start` when it names one.
/// `chosen` hears nothing when they cancel.
pub fn choose(
    gateway: &Entity<Gateway>,
    start: Option<PathBuf>,
    window: &mut Window,
    cx: &mut App,
    chosen: impl Fn(PathBuf, &mut Window, &mut App) + 'static,
) {
    let chosen: Chosen = Rc::new(chosen);
    if !gateway.read(cx).local {
        browse(gateway.clone(), start, chosen, window, cx);
        return;
    }
    let picked = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some("Choose".into()),
    });
    let gateway = gateway.clone();
    window
        .spawn(cx, async move |cx| {
            let picked = picked.await;
            cx.update(|window, cx| match picked {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.into_iter().next() {
                        chosen(path, window, cx);
                    }
                }
                Ok(Ok(None)) => {}
                // A desktop without a picker still has the gateway's folders.
                failed => {
                    if let Ok(Err(error)) = failed {
                        tracing::warn!(%error, "the system folder picker did not open");
                    }
                    browse(gateway, start, chosen, window, cx);
                }
            })
            .ok();
        })
        .detach();
}

fn browse(
    gateway: Entity<Gateway>,
    start: Option<PathBuf>,
    chosen: Chosen,
    window: &mut Window,
    cx: &mut App,
) {
    let browser = cx.new(|cx| Browser::new(gateway, start, chosen, window, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        let entered = browser.clone();
        dialog
            .title("Choose a folder on the gateway")
            .w(px(560.))
            .on_ok(move |_, window, cx| {
                entered.update(cx, |browser, cx| browser.entered(window, cx));
                false
            })
            .child(browser.clone())
    });
}

struct Browser {
    gateway: Entity<Gateway>,
    listing: Option<FolderListing>,
    failure: Option<ErrorReport>,
    busy: bool,
    hidden: bool,
    name: Entity<InputState>,
    chosen: Chosen,
}

impl Browser {
    fn new(
        gateway: Entity<Gateway>,
        start: Option<PathBuf>,
        chosen: Chosen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut browser = Self {
            gateway,
            listing: None,
            failure: None,
            busy: false,
            hidden: false,
            name: forms::line("", "New folder name", window, cx),
            chosen,
        };
        // A folder typed by hand may not exist yet: start at home then.
        browser.ask(
            Command::ListFolders {
                path: start.clone(),
            },
            cx,
            move |browser, cx| {
                if start.is_some() {
                    browser.open(None, cx);
                }
            },
        );
        browser
    }

    fn open(&mut self, path: Option<PathBuf>, cx: &mut Context<Self>) {
        self.ask(Command::ListFolders { path }, cx, |_, _| {});
    }

    /// Show the folder `command` answers with; `refused` runs when it fails.
    fn ask(
        &mut self,
        command: Command,
        cx: &mut Context<Self>,
        refused: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
    ) {
        if std::mem::replace(&mut self.busy, true) {
            return;
        }
        let gateway = self.gateway.clone();
        gateway::read(&gateway, command, cx, move |browser, result, cx| {
            browser.busy = false;
            match result {
                Ok(Reply::Folders(listing)) => {
                    browser.failure = None;
                    browser.listing = Some(listing);
                }
                Ok(_) => browser.failure = Some(gateway::unexpected("a folder")),
                Err(report) => {
                    browser.failure = Some(report);
                    refused(browser, cx);
                }
            }
        });
        cx.notify();
    }

    fn make(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = forms::written(&self.name, cx);
        let Some(listing) = &self.listing else { return };
        if name.is_empty() || self.busy {
            return;
        }
        let parent = listing.path.clone();
        self.ask(Command::CreateFolder { parent, name }, cx, |_, _| {});
        self.name
            .update(cx, |field, cx| field.set_value("", window, cx));
    }

    /// Enter makes the folder being named, or else takes the one shown.
    fn entered(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if forms::written(&self.name, cx).is_empty() {
            self.choose(window, cx);
        } else {
            self.make(window, cx);
        }
    }

    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(listing) = self.listing.as_ref().filter(|_| !self.busy) else {
            return;
        };
        let (path, chosen) = (listing.path.clone(), self.chosen.clone());
        window.close_dialog(cx);
        // The dialog beneath may be drawing this one's button right now.
        window.defer(cx, move |window, cx| chosen(path, window, cx));
    }
}

impl Render for Browser {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::of(cx);
        let path = self
            .listing
            .as_ref()
            .map_or("Reading folders…".to_owned(), |listing| {
                listing.path.display().to_string()
            });
        let above = self.listing.as_ref().and_then(|l| l.parent.clone());
        let home = self.listing.as_ref().and_then(|l| l.home.clone());
        let hidden = self.hidden;
        let mut rows = div().flex().flex_col();
        if let Some(listing) = &self.listing {
            let mut any = false;
            for entry in listing.entries.iter().filter(|e| hidden || !e.hidden) {
                any = true;
                let path = listing.child(&entry.name);
                let name = entry.name.clone();
                rows = rows.child(
                    ui::row(format!("folder-{name}"), cx)
                        .debug_selector(|| format!("folder:{name}"))
                        .pressable(cx)
                        .child(
                            Icon::new(
                                SharedString::from(format!("folder-icon-{name}")),
                                IconName::Folder,
                            )
                            .size(IconSize::Sm)
                            .color(c.accent_text)
                            .decorative(),
                        )
                        .child(ui::clipped(name.clone()))
                        .on_click(cx.listener(move |browser, _: &ClickEvent, _, cx| {
                            browser.open(Some(path.clone()), cx);
                        })),
                );
            }
            if !any {
                rows = rows.child(ui::muted("No folders inside", cx).px_2().py_1());
            }
            if listing.truncated {
                rows = rows.child(ui::small("Only the first folders are listed", cx).px_2());
            }
        }
        let ready = self.listing.is_some() && !self.busy;
        let naming = !forms::written(&self.name, cx).is_empty();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(ui::button(
                        "folders",
                        "Up",
                        ButtonVariant::Secondary,
                        ready && above.is_some(),
                        cx.listener(move |browser, _, _, cx| browser.open(above.clone(), cx)),
                    ))
                    .child(ui::button(
                        "folders",
                        "Home",
                        ButtonVariant::Secondary,
                        ready && home.is_some(),
                        cx.listener(move |browser, _, _, cx| browser.open(home.clone(), cx)),
                    ))
                    .child(ui::clipped(path).text_sm())
                    .child(ui::check(
                        "Hidden folders",
                        hidden,
                        cx.listener(|browser, shown: &bool, _, cx| {
                            browser.hidden = *shown;
                            cx.notify();
                        }),
                    )),
            )
            .children(
                self.failure
                    .as_ref()
                    .map(|report| ui::problem("The folder did not open", report, cx)),
            )
            .child(
                div()
                    .id("folder-list")
                    .h(px(280.))
                    .overflow_y_scroll()
                    .rounded_md()
                    .border_1()
                    .border_color(c.border_subtle)
                    .p_1()
                    .child(rows),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(ui::filled(
                        "New folder name",
                        Input::new(&self.name).aria_label("New folder name"),
                    ))
                    .child(ui::button(
                        "folders",
                        "New folder",
                        ButtonVariant::Secondary,
                        ready && naming,
                        cx.listener(|browser, _, window, cx| browser.make(window, cx)),
                    )),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(ui::button(
                        "folders",
                        "Cancel",
                        ButtonVariant::Ghost,
                        true,
                        |_, window, cx| window.close_dialog(cx),
                    ))
                    .child(ui::button(
                        "folders",
                        "Use this folder",
                        ButtonVariant::Primary,
                        ready,
                        cx.listener(|browser, _, window, cx| browser.choose(window, cx)),
                    )),
            )
    }
}
