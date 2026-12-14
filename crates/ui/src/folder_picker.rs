//! Choosing a folder on the gateway host. A desktop window whose gateway runs
//! on the same computer opens the system's own folder picker; everywhere else
//! (the web client, a remote gateway) the picker lists the gateway's folders
//! with `ListFolders` and makes new ones with `CreateFolder`.
use crate::{call, error::ErrorNotice};
use a206_core::{Command, ErrorReport, Reply, browse::FolderListing};
use fc_dioxus::prelude::*;

/// Whether the system's folder picker shows the gateway's own disk here.
pub(crate) fn native_available() -> bool {
    #[cfg(feature = "desktop")]
    {
        crate::menu::desktop::in_window()
            && matches!(crate::vault::placement(), crate::vault::Placement::Local(_))
    }
    #[cfg(not(feature = "desktop"))]
    {
        false
    }
}

/// Ask the system's folder picker for a folder, starting in `start` when it
/// names one. `None` when the user cancels.
#[cfg(feature = "desktop")]
pub(crate) async fn pick_native(start: String) -> Option<String> {
    let mut dialog = rfd::AsyncFileDialog::new()
        .set_title("Choose the project folder")
        .set_can_create_directories(true);
    let start = std::path::PathBuf::from(start);
    if start.is_absolute() && start.is_dir() {
        dialog = dialog.set_directory(&start);
    }
    let folder = dialog.pick_folder().await?;
    Some(folder.path().to_string_lossy().into_owned())
}
#[cfg(not(feature = "desktop"))]
pub(crate) async fn pick_native(_start: String) -> Option<String> {
    None
}

/// The gateway's folders, starting at `start` (or home when it is empty or
/// cannot be listed). `onchoose` gets the folder shown when the user picks it.
#[component]
pub(crate) fn GatewayFolders(
    start: String,
    onchoose: EventHandler<String>,
    oncancel: EventHandler<()>,
) -> Element {
    let mut listing = use_signal(|| None::<FolderListing>);
    let mut failure = use_signal(|| None::<ErrorReport>);
    let mut loading = use_signal(|| false);
    let mut show_hidden = use_signal(|| false);
    let mut new_name = use_signal(String::new);
    let mut open = move |path: Option<String>, fallback: bool| {
        loading.set(true);
        spawn(async move {
            let mut answer = call(Command::ListFolders { path: path.clone() }).await;
            // A folder typed by hand may not exist yet: start at home instead.
            if answer.is_err() && fallback && path.is_some() {
                answer = call(Command::ListFolders { path: None }).await;
            }
            match answer {
                Ok(Reply::Folders(found)) => {
                    failure.set(None);
                    listing.set(Some(found));
                }
                Ok(_) => {}
                Err(report) => failure.set(Some(report)),
            }
            loading.set(false);
        });
    };
    use_hook(move || {
        // Whitespace is kept: a folder's name may end in a space.
        open((!start.trim().is_empty()).then_some(start), true);
    });
    let make = move |_| {
        let Some(parent) = listing.peek().as_ref().map(|l| l.path.clone()) else {
            return;
        };
        let name = new_name.peek().trim().to_owned();
        if name.is_empty() {
            return;
        }
        loading.set(true);
        spawn(async move {
            match call(Command::CreateFolder { parent, name }).await {
                Ok(Reply::Folders(made)) => {
                    failure.set(None);
                    new_name.set(String::new());
                    listing.set(Some(made));
                }
                Ok(_) => {}
                Err(report) => failure.set(Some(report)),
            }
            loading.set(false);
        });
    };
    let current = listing.read().clone();
    let busy = loading();
    let hidden_shown = show_hidden();
    let can_make = current.is_some() && !new_name().trim().is_empty() && !busy;
    rsx! { Card {
        CardHeader {
            CardHeading {
                CardTitle { level: HeadingLevel::H3, "Folders on the gateway" }
                CardSubtitle { if let Some(current) = &current { "{current.path}" } else { "Loading…" } }
            }
        }
        CardBody { Stack {
            if let Some(report) = failure() {
                ErrorNotice { report, title: "Could not open the folder".to_string(), dismiss: move |()| failure.set(None) }
            }
            Cluster { gap: ClusterGap::S2,
                Button { variant: ButtonVariant::Ghost, size: ButtonSize::Sm,
                    availability: Availability::enabled_when(!busy && current.as_ref().is_some_and(|c| c.parent.is_some())),
                    onclick: move |_| {
                        let parent = listing.peek().as_ref().and_then(|l| l.parent.clone());
                        if parent.is_some() { open(parent, false); }
                    },
                    Icon { name: IconName::ArrowUp, size: IconSize::Sm } "Up" }
                Button { variant: ButtonVariant::Ghost, size: ButtonSize::Sm,
                    availability: Availability::enabled_when(!busy && current.as_ref().is_some_and(|c| c.home.is_some())),
                    onclick: move |_| open(None, false),
                    Icon { name: IconName::Home, size: IconSize::Sm } "Home" }
                Checkbox { label: rsx! { "Show hidden folders" }, onchange: move |on: bool| show_hidden.set(on) }
            }
            if let Some(current) = &current {
                {
                    let shown: Vec<_> = current.entries.iter().filter(|e| hidden_shown || !e.hidden).cloned().collect();
                    if shown.is_empty() {
                        rsx! { Text { tone: TextTone::Muted, "No folders inside." } }
                    } else {
                        rsx! { List { dense: true, divided: true, class: "a206-folder-list",
                            for entry in shown {
                                {
                                    let path = current.child(&entry.name);
                                    rsx! { ListItem { key: "{entry.name}",
                                        leading: rsx! { Icon { name: IconName::Folder, size: IconSize::Sm } },
                                        headline_clipped: Clipped::lines(entry.name.clone(), 1),
                                        availability: Availability::enabled_when(!busy),
                                        action: ListAction::Button(EventHandler::new(move |_| open(Some(path.clone()), false))),
                                    } }
                                }
                            }
                        } }
                    }
                }
                if current.truncated { Text { tone: TextTone::Muted, "Only the first folders are listed; type the path above to go deeper." } }
            }
            // Enter in the name makes the folder (keyboard.js).
            Cluster { gap: ClusterGap::S2, "data-a206-default-scope": "true",
                Input { aria_label: "New folder name", value: ReadSignal::from(new_name), oninput: move |v| new_name.set(v), placeholder: "New folder name" }
                Button { variant: ButtonVariant::Secondary, size: ButtonSize::Sm, aria_label: "New folder", availability: Availability::enabled_when(can_make), onclick: make,
                    Icon { name: IconName::Plus, size: IconSize::Sm } "New folder" }
            }
        } }
        CardFooter {
            Button { variant: ButtonVariant::Ghost, size: ButtonSize::Sm, onclick: move |_| oncancel.call(()), "Cancel" }
            Button { variant: ButtonVariant::Primary, size: ButtonSize::Sm,
                aria_label: "Use this folder", availability: Availability::enabled_when(!busy && current.is_some()),
                onclick: move |_| if let Some(current) = listing.peek().as_ref() { onchoose.call(current.path.clone()); },
                "Use this folder" }
        }
    } }
}
