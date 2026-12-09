//! The menu bar as the desktop app's system menus, and what its items do.
use super::{APP, Command, Item, Key, Menu, Platform, Shortcut, System, bar};
use crate::{State, palette, route::Route, shell::NavWidths};
use dioxus::desktop::muda::{
    self, AboutMetadata, IsMenuItem, MenuItem, PredefinedMenuItem, Submenu,
    accelerator::Accelerator,
};
use dioxus::prelude::*;

/// Why the menu bar could not be built; the window then keeps the desktop
/// renderer's default menus.
#[derive(Debug, thiserror::Error)]
pub(crate) enum MenuError {
    #[error("the menu shortcut {shortcut} is not one the system accepts")]
    Shortcut {
        shortcut: String,
        #[source]
        source: muda::accelerator::AcceleratorParseError,
    },
    #[error("the system refused a menu item")]
    Append(#[source] muda::Error),
}

/// The desktop window's configuration, with this app's menu bar.
pub fn config() -> dioxus::desktop::Config {
    let config = dioxus::desktop::Config::new();
    match build(&bar(Platform::current())) {
        Ok(menu) => config.with_menu(menu),
        Err(error) => {
            tracing::warn!(
                error = &error as &dyn std::error::Error,
                "could not build the menu bar; keeping the default menus"
            );
            config
        }
    }
}

fn build(menus: &[Menu]) -> Result<muda::Menu, MenuError> {
    let bar = muda::Menu::new();
    for menu in menus {
        bar.append(&submenu(menu)?).map_err(MenuError::Append)?;
    }
    Ok(bar)
}

fn submenu(menu: &Menu) -> Result<Submenu, MenuError> {
    let submenu = Submenu::new(text(&menu.title), true);
    for item in &menu.items {
        let built: Box<dyn IsMenuItem> = match item {
            Item::Command {
                label,
                command,
                shortcut,
            } => Box::new(MenuItem::with_id(
                command.id(),
                text(label),
                true,
                shortcut.map(accelerator).transpose()?,
            )),
            Item::System(system) => system_item(*system),
            Item::Separator => Box::new(PredefinedMenuItem::separator()),
            Item::Submenu(menu) => Box::new(self::submenu(menu)?),
        };
        submenu.append(built.as_ref()).map_err(MenuError::Append)?;
    }
    Ok(submenu)
}

/// `label` as the system's menus show it: a lone `&` marks the next letter
/// as the item's access key, so a shown one is doubled ("Files & git").
fn text(label: &str) -> String {
    label.replace('&', "&&")
}

/// The shortcut as the system's menus write it.
fn shortcut_text(shortcut: Shortcut) -> String {
    let key = match shortcut.key {
        Key::Letter(letter) => letter.to_string(),
        Key::Digit(digit) => digit.to_string(),
        Key::Comma => "Comma".to_owned(),
        Key::Backslash => "Backslash".to_owned(),
    };
    let shift = if shortcut.shift { "Shift+" } else { "" };
    format!("CmdOrCtrl+{shift}{key}")
}

fn accelerator(shortcut: Shortcut) -> Result<Accelerator, MenuError> {
    let text = shortcut_text(shortcut);
    text.parse().map_err(|source| MenuError::Shortcut {
        shortcut: text,
        source,
    })
}

fn system_item(system: System) -> Box<dyn IsMenuItem> {
    let predefined = match system {
        System::About => PredefinedMenuItem::about(
            Some(&format!("About {APP}")),
            Some(AboutMetadata {
                name: Some(APP.to_owned()),
                version: Some(env!("CARGO_PKG_VERSION").to_owned()),
                ..AboutMetadata::default()
            }),
        ),
        System::Services => PredefinedMenuItem::services(None),
        System::Hide => PredefinedMenuItem::hide(Some(&format!("Hide {APP}"))),
        System::HideOthers => PredefinedMenuItem::hide_others(None),
        System::ShowAll => PredefinedMenuItem::show_all(None),
        System::Quit => PredefinedMenuItem::quit(Some(&format!("Quit {APP}"))),
        System::CloseWindow => PredefinedMenuItem::close_window(None),
        System::Undo => PredefinedMenuItem::undo(None),
        System::Redo => PredefinedMenuItem::redo(None),
        System::Cut => PredefinedMenuItem::cut(None),
        System::Copy => PredefinedMenuItem::copy(None),
        System::Paste => PredefinedMenuItem::paste(None),
        System::SelectAll => PredefinedMenuItem::select_all(None),
        System::Minimize => PredefinedMenuItem::minimize(None),
        System::Zoom => PredefinedMenuItem::maximize(Some("Zoom")),
        System::Fullscreen => PredefinedMenuItem::fullscreen(None),
        System::BringAllToFront => PredefinedMenuItem::bring_all_to_front(None),
        // The desktop renderer opens its inspector for this id.
        System::DeveloperTools => {
            return Box::new(MenuItem::with_id(
                "dioxus-toggle-dev-tools",
                "Toggle Developer Tools",
                true,
                None,
            ));
        }
    };
    Box::new(predefined)
}

/// Runs the menu bar's items in this window. Rendered by the shell only in
/// a desktop window, where the system's menus exist.
#[component]
pub(crate) fn MenuCommands() -> Element {
    dioxus::desktop::use_muda_event_handler(move |event| {
        if let Some(command) = super::command(event.id().as_ref()) {
            run(command);
        }
    });
    rsx! {}
}

/// The menu item whose shortcut `event` is, on Windows only: there the
/// menus show their shortcuts but the window never routes keys to them (the
/// renderer does not translate menu accelerators), so the shell's key
/// handler runs them. macOS and GTK deliver shortcuts to the menus.
pub(crate) fn shortcut(event: &KeyboardEvent) -> Option<Command> {
    if !cfg!(target_os = "windows") || !in_window() {
        return None;
    }
    super::command_for_key(&bar(Platform::current()), event.code(), event.modifiers())
}

/// Whether this app runs in a desktop window, which has system menus.
/// Outside any component (a test asking directly) there is no window.
pub(crate) fn in_window() -> bool {
    dioxus::core::Runtime::try_current()
        .is_some_and(|runtime| runtime.try_current_scope_id().is_some())
        && try_consume_context::<dioxus::desktop::DesktopContext>().is_some()
}

pub(crate) fn run(command: Command) {
    let state = consume_context::<State>();
    let palette::Open(mut palette) = consume_context::<palette::Open>();
    let route = dioxus::router::router().current::<Route>();
    let overlays = try_consume_context::<crate::overlays::Overlays>();
    let now = super::Now {
        setup: *state.setup.peek(),
        modal_open: overlays.is_some_and(|o| o.any_modal_open()),
        settings_open: overlays.is_some_and(|o| o.settings_is_open()),
        settings_busy: overlays.is_some_and(|o| o.settings_is_busy()),
        ready: state.ready(),
    };
    if !command.allowed(now) {
        return;
    }
    if command.changes_page(&route)
        && let Some(super::FrameFocus(mut refocus)) = try_consume_context()
    {
        refocus.set(true);
    }
    match command {
        Command::Quit => dioxus::desktop::window().close(),
        Command::Run(action) => {
            palette.set(false);
            palette::run(state, action);
        }
        Command::Palette => {
            if crate::shell::can_open_palette(
                matches!(route, Route::Appearance {}),
                overlays.is_some_and(|o| o.any_modal_open()),
            ) {
                palette.set(true);
            }
        }
        Command::ToggleSidebar => consume_context::<NavWidths>().toggle(&route),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::menu::commands;

    #[test]
    fn an_ampersand_is_shown_not_taken_as_an_access_key() {
        assert_eq!(text("Files & git"), "Files && git");
        assert_eq!(text("Go"), "Go");
    }

    #[test]
    fn every_shortcut_is_one_the_system_accepts() {
        for platform in [Platform::Mac, Platform::Other] {
            for (command, shortcut) in commands(&bar(platform)) {
                if let Some(shortcut) = shortcut {
                    assert!(
                        accelerator(shortcut).is_ok(),
                        "{command:?}: {}",
                        shortcut_text(shortcut)
                    );
                }
            }
        }
    }
}
