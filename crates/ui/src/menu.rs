//! The menu bar the desktop app shows with the system's own menus.
//!
//! It holds every place the sidebar leads to, under Go, and what the user
//! does now and then rather than in the course of their work: a new
//! conversation, the command palette, importing settings, setting up,
//! appearance and the window itself. The menus follow each platform's
//! conventions: on macOS the first menu is the app's own (About, Settings,
//! Hide, Quit); elsewhere File holds Settings and Quit, and Help holds About.
//!
//! The model here is plain data, so it is tested without a window; the
//! `desktop` feature builds it into the system's menus and runs its items.
// Only the desktop build shows the menus; elsewhere the model is tested alone.
#![cfg_attr(not(feature = "desktop"), allow(dead_code))]
use crate::{overlays::SettingsSection, palette::Action, route::Route, tasks::Task};
use dioxus::prelude::*;

/// What choosing a menu item does.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Command {
    /// What the command palette's entry of the same kind does.
    Run(Action),
    /// Open the command palette.
    Palette,
    /// Fold the sidebar to its icon rail, or open it out.
    ToggleSidebar,
    /// Close the window, which ends the app. On macOS the system's own Quit
    /// does this instead.
    Quit,
}

impl Command {
    /// Whether it may run now, as the controls on the page it stands for
    /// would: never while gateway setup replaces the workspace or a task
    /// dialog (setup steps, an import) holds the window, as a modal sheet
    /// disables an app's menus; New Chat only while the gateway can take a
    /// conversation. Quit always runs.
    pub(crate) fn allowed(&self, now: Now) -> bool {
        match self {
            Self::Quit => true,
            _ if now.setup => false,
            Self::Run(Action::Settings(_) | Action::ModePrompts | Action::Appearance)
                if now.settings_open =>
            {
                !now.settings_busy
            }
            _ if now.modal_open => false,
            Self::Run(Action::NewConversation) => now.ready,
            _ => true,
        }
    }
    /// Whether choosing it on `shown` shows another page, which takes away
    /// whatever the page it leaves had focused.
    pub(crate) fn changes_page(&self, shown: &Route) -> bool {
        match self {
            Self::Run(Action::Open(route)) => !route.is_current(shown),
            Self::Run(Action::NewConversation) => true,
            _ => false,
        }
    }
    /// The menu item's id, which the system hands back when it is chosen.
    pub(crate) fn id(&self) -> String {
        match self {
            Self::Run(Action::Open(route)) => format!("go:{route}"),
            Self::Run(Action::Settings(section)) => format!("settings:{}", section.id()),
            Self::Run(Action::ModePrompts) => "mode-prompts".into(),
            Self::Run(Action::Appearance) => "appearance".into(),
            Self::Run(Action::Task(Task::GetStarted)) => "task:get-started".into(),
            Self::Run(Action::Task(Task::Import)) => "task:import".into(),
            Self::Run(Action::NewConversation) => "new-conversation".into(),
            // The palette's conversation actions are not menu items.
            Self::Run(other) => format!("{other:?}"),
            Self::Palette => "palette".into(),
            Self::ToggleSidebar => "toggle-sidebar".into(),
            Self::Quit => "quit".into(),
        }
    }
}

/// What decides whether a menu item may run.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Now {
    /// Gateway setup replaces the workspace.
    pub(crate) setup: bool,
    /// Any shell modal dialog is open over the page.
    pub(crate) modal_open: bool,
    /// The Settings dialog is open.
    pub(crate) settings_open: bool,
    /// A child dialog or in-flight operation inside Settings blocks switching/closing.
    pub(crate) settings_busy: bool,
    /// The gateway answers and is not busy.
    pub(crate) ready: bool,
}

/// Set by an item that shows another page: the shell focuses its frame
/// again once the page is drawn, since the page it left may have held the
/// focus, and keys then reach the shell's handler again.
#[derive(Clone, Copy)]
pub(crate) struct FrameFocus(pub(crate) Signal<bool>);

/// A key that chooses an item together with the platform's command key:
/// ⌘ on macOS, Ctrl elsewhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Shortcut {
    pub(crate) shift: bool,
    pub(crate) key: Key,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Key {
    /// An uppercase ASCII letter.
    Letter(char),
    Digit(u8),
    Comma,
    Backslash,
}

impl Key {
    /// The physical key, as a key event names it whatever the layout.
    fn code(self) -> Option<Code> {
        match self {
            Self::Letter(letter) => format!("Key{letter}").parse().ok(),
            Self::Digit(digit) => format!("Digit{digit}").parse().ok(),
            Self::Comma => Some(Code::Comma),
            Self::Backslash => Some(Code::Backslash),
        }
    }
}

const fn command_key(key: Key) -> Option<Shortcut> {
    Some(Shortcut { shift: false, key })
}

/// Items the system provides and runs itself, in its own words and with its
/// own shortcuts. Each platform shows those it supports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum System {
    About,
    Services,
    Hide,
    HideOthers,
    ShowAll,
    Quit,
    CloseWindow,
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
    Minimize,
    Zoom,
    Fullscreen,
    BringAllToFront,
    /// The web view's inspector, in debug builds only; the desktop renderer
    /// answers it by its id.
    DeveloperTools,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Item {
    Command {
        label: String,
        command: Command,
        shortcut: Option<Shortcut>,
    },
    System(System),
    Separator,
    Submenu(Menu),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Menu {
    pub(crate) title: String,
    pub(crate) items: Vec<Item>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Platform {
    Mac,
    Other,
}

impl Platform {
    pub(crate) const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::Mac
        } else {
            Self::Other
        }
    }
}

fn item(label: impl Into<String>, command: Command, shortcut: Option<Shortcut>) -> Item {
    Item::Command {
        label: label.into(),
        command,
        shortcut,
    }
}

fn open(route: Route, shortcut: Option<Shortcut>) -> Item {
    item(route.label(), Command::Run(Action::Open(route)), shortcut)
}

fn menu(title: &str, items: Vec<Item>) -> Menu {
    Menu {
        title: title.to_owned(),
        items,
    }
}

const APP: &str = "Agent 206";

/// The Settings menu items shared between the top-level Settings menu
/// (Linux/Windows) and the Settings submenu inside the macOS App menu.
fn settings_items() -> Vec<Item> {
    use Item::Separator;
    let section = |s: SettingsSection| item(s.label(), Command::Run(Action::Settings(s)), None);
    vec![
        section(SettingsSection::General),
        Separator,
        section(SettingsSection::Connections),
        section(SettingsSection::Messengers),
        section(SettingsSection::Joshua),
        Separator,
        section(SettingsSection::Tools),
        section(SettingsSection::Security),
        section(SettingsSection::Gateway),
        Separator,
        item("Mode Prompts…", Command::Run(Action::ModePrompts), None),
        item("Appearance…", Command::Run(Action::Appearance), None),
    ]
}

/// The menu bar for `platform`, left to right.
pub(crate) fn bar(platform: Platform) -> Vec<Menu> {
    use Item::{Separator, System as S};
    let mac = platform == Platform::Mac;
    let settings = || {
        item(
            "Settings…",
            Command::Run(Action::Settings(SettingsSection::General)),
            command_key(Key::Comma),
        )
    };
    let about = || S(System::About);

    let mut menus = vec![];
    if mac {
        menus.push(menu(
            APP,
            vec![
                about(),
                Separator,
                settings(),
                Item::Submenu(menu("Settings", settings_items())),
                Separator,
                S(System::Services),
                Separator,
                S(System::Hide),
                S(System::HideOthers),
                S(System::ShowAll),
                Separator,
                S(System::Quit),
            ],
        ));
    }

    let mut file = vec![
        item(
            "New Chat",
            Command::Run(Action::NewConversation),
            command_key(Key::Letter('N')),
        ),
        Separator,
        item(
            "Import Settings…",
            Command::Run(Action::Task(Task::Import)),
            None,
        ),
    ];
    if mac {
        file.extend([Separator, S(System::CloseWindow)]);
    } else {
        file.extend([
            Separator,
            settings(),
            Separator,
            item("Quit", Command::Quit, command_key(Key::Letter('Q'))),
        ]);
    }
    menus.push(menu("File", file));

    menus.push(menu(
        "Edit",
        vec![
            S(System::Undo),
            S(System::Redo),
            Separator,
            S(System::Cut),
            S(System::Copy),
            S(System::Paste),
            S(System::SelectAll),
            Separator,
            item(
                "Search Messages…",
                Command::Run(Action::Open(Route::Conversations {})),
                Some(Shortcut {
                    shift: true,
                    key: Key::Letter('F'),
                }),
            ),
        ],
    ));

    let mut view = vec![
        item(
            "Command Palette…",
            Command::Palette,
            command_key(Key::Letter('K')),
        ),
        item(
            "Toggle Sidebar",
            Command::ToggleSidebar,
            command_key(Key::Backslash),
        ),
    ];
    if mac {
        view.extend([Separator, S(System::Fullscreen)]);
    }
    if cfg!(debug_assertions) {
        view.extend([Separator, S(System::DeveloperTools)]);
    }
    menus.push(menu("View", view));

    menus.push(menu("Go", go()));

    if !mac {
        menus.push(menu("Settings", settings_items()));
    }

    if mac {
        menus.push(menu(
            "Window",
            vec![
                S(System::Minimize),
                S(System::Zoom),
                Separator,
                S(System::BringAllToFront),
            ],
        ));
    }

    let mut help = vec![item(
        "Get Started…",
        Command::Run(Action::Task(Task::GetStarted)),
        None,
    )];
    if !mac {
        help.extend([Separator, about()]);
    }
    menus.push(menu("Help", help));
    menus
}

/// Every workspace page the sidebar leads to, in its groups. The first group
/// answers to the command key and 1, 2, 3.
fn go() -> Vec<Item> {
    let mut items = vec![];
    let mut digit = 0;
    for (index, section) in Route::navigation().into_iter().enumerate() {
        if index > 0 {
            items.push(Item::Separator);
        }
        for route in section.items {
            let shortcut = (index == 0 && digit < 9).then(|| {
                digit += 1;
                Shortcut {
                    shift: false,
                    key: Key::Digit(digit),
                }
            });
            items.push(open(route, shortcut));
        }
    }
    items
}

/// Every command item of `menus`, submenus included.
pub(crate) fn commands(menus: &[Menu]) -> Vec<(Command, Option<Shortcut>)> {
    fn walk(items: &[Item], out: &mut Vec<(Command, Option<Shortcut>)>) {
        for item in items {
            match item {
                Item::Command {
                    command, shortcut, ..
                } => out.push((command.clone(), *shortcut)),
                Item::Submenu(menu) => walk(&menu.items, out),
                Item::System(_) | Item::Separator => {}
            }
        }
    }
    let mut out = vec![];
    for menu in menus {
        walk(&menu.items, &mut out);
    }
    out
}

/// The command the item with `id` runs, if it is one of this app's.
pub(crate) fn command(id: &str) -> Option<Command> {
    commands(&bar(Platform::current()))
        .into_iter()
        .map(|(command, _)| command)
        .find(|command| command.id() == id)
}

/// The command whose shortcut is `code` with `modifiers` in `menus`, with
/// Ctrl as the command key: Shift only where the item asks for it, and no
/// Alt or Meta.
pub(crate) fn command_for_key(menus: &[Menu], code: Code, modifiers: Modifiers) -> Option<Command> {
    if !modifiers.ctrl() || modifiers.alt() || modifiers.meta() {
        return None;
    }
    commands(menus).into_iter().find_map(|(command, shortcut)| {
        let shortcut = shortcut?;
        (shortcut.shift == modifiers.shift() && shortcut.key.code() == Some(code))
            .then_some(command)
    })
}

/// The menu item whose shortcut `event` is, where the window does not
/// deliver shortcuts to its menus itself; elsewhere none.
pub(crate) fn shortcut(event: &KeyboardEvent) -> Option<Command> {
    #[cfg(feature = "desktop")]
    {
        desktop::shortcut(event)
    }
    #[cfg(not(feature = "desktop"))]
    {
        let _ = event;
        None
    }
}

/// Runs a menu item that [`shortcut`] found. Only a desktop window has
/// menus, so elsewhere there is never one to run.
pub(crate) fn run(command: Command) {
    #[cfg(feature = "desktop")]
    desktop::run(command);
    #[cfg(not(feature = "desktop"))]
    let _ = command;
}

#[cfg(feature = "desktop")]
pub(crate) mod desktop;

/// Whether this runtime shows a native system menu bar (desktop windows only;
/// false on web, TUI and unit tests without a desktop window).
pub(crate) fn has_system_menu() -> bool {
    #[cfg(feature = "desktop")]
    {
        desktop::in_window()
    }
    #[cfg(not(feature = "desktop"))]
    {
        false
    }
}

/// Runs the menu bar's items where the app has system menus: in a desktop
/// window, not in a browser, a terminal or a test.
#[component]
pub(crate) fn MenuBar() -> Element {
    #[cfg(feature = "desktop")]
    {
        let in_window = use_hook(desktop::in_window);
        if in_window {
            return rsx! { desktop::MenuCommands {} };
        }
    }
    rsx! {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offered(platform: Platform) -> Vec<Command> {
        commands(&bar(platform))
            .into_iter()
            .map(|(command, _)| command)
            .collect()
    }

    #[test]
    fn every_place_the_sidebar_leads_is_in_the_menus() {
        let home = Route::Workspace {};
        for platform in [Platform::Mac, Platform::Other] {
            let menus = bar(platform);
            let offered = offered(platform);
            for page in Route::pages() {
                assert!(
                    offered.contains(&Command::Run(Action::Open(page.clone()))),
                    "{platform:?} misses {page:?}"
                );
            }
            let go_menu = menus.iter().find(|m| m.title == "Go").expect("Go menu");
            assert!(
                !go_menu
                    .items
                    .iter()
                    .any(|i| matches!(i, Item::Submenu(sub) if sub.title == "Settings")),
                "{platform:?} Go menu must not hold Settings submenu"
            );
            for section in crate::overlays::SettingsSection::ALL {
                let cmd = Command::Run(Action::Settings(section));
                assert!(offered.contains(&cmd), "{platform:?} misses {section:?}");
                assert!(!cmd.changes_page(&home), "{section:?} must not change page");
            }
            let mode_prompts = Command::Run(Action::ModePrompts);
            assert!(
                offered.contains(&mode_prompts),
                "{platform:?} misses ModePrompts"
            );
            assert!(!mode_prompts.changes_page(&home));
        }
    }

    #[test]
    fn occasional_actions_are_in_the_menus_on_every_platform() {
        for platform in [Platform::Mac, Platform::Other] {
            let offered = offered(platform);
            for command in [
                Command::Run(Action::NewConversation),
                Command::Run(Action::Appearance),
                Command::Run(Action::Task(Task::Import)),
                Command::Run(Action::Task(Task::GetStarted)),
                Command::Palette,
                Command::ToggleSidebar,
            ] {
                assert!(
                    offered.contains(&command),
                    "{platform:?} misses {command:?}"
                );
            }
        }
        // macOS quits from its app menu; elsewhere File quits.
        assert!(!offered(Platform::Mac).contains(&Command::Quit));
        assert!(offered(Platform::Other).contains(&Command::Quit));
    }

    #[test]
    fn the_first_menu_follows_the_platform() {
        let mac = bar(Platform::Mac);
        assert_eq!(mac[0].title, APP);
        assert!(mac[0].items.contains(&Item::System(System::About)));
        assert!(mac[0].items.contains(&Item::System(System::Quit)));
        assert!(
            mac[0]
                .items
                .iter()
                .any(|i| matches!(i, Item::Submenu(sub) if sub.title == "Settings")),
            "macOS App menu must contain Settings submenu"
        );
        let mac_appearance = commands(&mac)
            .into_iter()
            .filter(|(c, _)| *c == Command::Run(Action::Appearance))
            .count();
        assert_eq!(mac_appearance, 1, "Appearance must appear once on macOS");
        let other = bar(Platform::Other);
        assert_eq!(other[0].title, "File");
        let titles: Vec<_> = other.iter().map(|menu| menu.title.as_str()).collect();
        assert_eq!(titles, ["File", "Edit", "View", "Go", "Settings", "Help"]);
        let other_appearance = commands(&other)
            .into_iter()
            .filter(|(c, _)| *c == Command::Run(Action::Appearance))
            .count();
        assert_eq!(
            other_appearance, 1,
            "Appearance must appear once on non-macOS"
        );
        for menu in &other {
            assert!(!menu.items.contains(&Item::System(System::Quit)));
        }
    }

    #[test]
    fn no_two_items_share_a_shortcut() {
        for platform in [Platform::Mac, Platform::Other] {
            let mut seen: Vec<(Shortcut, Command)> = vec![];
            for (command, shortcut) in commands(&bar(platform)) {
                let Some(shortcut) = shortcut else { continue };
                if let Some((_, other)) = seen.iter().find(|(taken, _)| *taken == shortcut) {
                    assert_eq!(*other, command, "{platform:?}: {shortcut:?} is taken twice");
                }
                seen.push((shortcut, command));
            }
        }
    }

    #[test]
    fn each_item_is_found_again_by_its_id() {
        for (offered, _) in commands(&bar(Platform::current())) {
            assert_eq!(command(&offered.id()).as_ref(), Some(&offered));
        }
        assert_eq!(command("dioxus-toggle-dev-tools"), None);
        assert_eq!(command("go:/nowhere"), None);
    }

    #[test]
    fn a_shortcut_pressed_with_the_command_key_finds_its_item() {
        let menus = bar(Platform::Other);
        let ctrl = Modifiers::CONTROL;
        assert_eq!(
            command_for_key(&menus, Code::KeyN, ctrl),
            Some(Command::Run(Action::NewConversation))
        );
        assert_eq!(
            command_for_key(&menus, Code::KeyQ, ctrl),
            Some(Command::Quit)
        );
        assert_eq!(
            command_for_key(&menus, Code::Digit2, ctrl),
            Some(Command::Run(Action::Open(Route::Conversations {})))
        );
        assert_eq!(
            command_for_key(&menus, Code::Comma, ctrl),
            Some(Command::Run(Action::Settings(
                crate::overlays::SettingsSection::General
            )))
        );
        assert_eq!(
            command_for_key(&menus, Code::Backslash, ctrl),
            Some(Command::ToggleSidebar)
        );
        assert_eq!(
            command_for_key(&menus, Code::KeyF, ctrl | Modifiers::SHIFT),
            Some(Command::Run(Action::Open(Route::Conversations {})))
        );
        // Shift only where the item asks for it, never Alt or Meta, and
        // nothing without the command key.
        assert_eq!(command_for_key(&menus, Code::KeyF, ctrl), None);
        assert_eq!(
            command_for_key(&menus, Code::KeyN, ctrl | Modifiers::SHIFT),
            None
        );
        assert_eq!(
            command_for_key(&menus, Code::KeyN, ctrl | Modifiers::ALT),
            None
        );
        assert_eq!(
            command_for_key(&menus, Code::KeyN, ctrl | Modifiers::META),
            None
        );
        assert_eq!(
            command_for_key(&menus, Code::KeyN, Modifiers::empty()),
            None
        );
        assert_eq!(command_for_key(&menus, Code::KeyZ, ctrl), None);
    }

    #[test]
    fn items_wait_while_setup_or_a_task_holds_the_window() {
        let free = Now {
            ready: true,
            ..Now::default()
        };
        let go = Command::Run(Action::Open(Route::Projects {}));
        let new_chat = Command::Run(Action::NewConversation);
        let settings_tab =
            Command::Run(Action::Settings(crate::overlays::SettingsSection::Security));
        assert!(go.allowed(free));
        assert!(new_chat.allowed(free));
        assert!(settings_tab.allowed(free));
        // Setup or a non-settings modal holds the window.
        for held in [
            Now {
                modal_open: true,
                ..free
            },
            Now {
                setup: true,
                ..free
            },
        ] {
            for command in [
                &go,
                &new_chat,
                &Command::Palette,
                &Command::Run(Action::Task(Task::GetStarted)),
                &settings_tab,
            ] {
                assert!(!command.allowed(held), "{command:?} {held:?}");
            }
            assert!(Command::Quit.allowed(held));
        }
        // While Settings is open and idle, switching Settings tabs or opening
        // Mode prompts / Appearance from the same Settings menu is allowed,
        // while Go / New Chat / Palette stay blocked.
        let settings_idle = Now {
            modal_open: true,
            settings_open: true,
            settings_busy: false,
            ..free
        };
        let mode_prompts = Command::Run(Action::ModePrompts);
        let appearance = Command::Run(Action::Appearance);
        assert!(settings_tab.allowed(settings_idle));
        assert!(mode_prompts.allowed(settings_idle));
        assert!(appearance.allowed(settings_idle));
        assert!(!go.allowed(settings_idle));
        assert!(!new_chat.allowed(settings_idle));
        assert!(!Command::Palette.allowed(settings_idle));
        // While Settings is busy, switching Settings tabs or opening sibling
        // settings dialogs is also blocked.
        let settings_busy = Now {
            settings_busy: true,
            ..settings_idle
        };
        assert!(!settings_tab.allowed(settings_busy));
        assert!(!mode_prompts.allowed(settings_busy));
        assert!(!appearance.allowed(settings_busy));
        // New Chat waits for a gateway that can take it, as its buttons do.
        assert!(!new_chat.allowed(Now::default()));
        assert!(go.allowed(Now::default()));
    }

    #[test]
    fn only_items_that_show_another_page_take_focus_back() {
        let home = Route::Workspace {};
        let chat = Route::Conversations {};
        assert!(Command::Run(Action::Open(home.clone())).changes_page(&chat));
        assert!(Command::Run(Action::NewConversation).changes_page(&chat));
        // Search Messages on the Chat area keeps its search field focused.
        assert!(!Command::Run(Action::Open(chat.clone())).changes_page(&chat));
        assert!(
            !Command::Run(Action::Open(Route::Memory { project: None })).changes_page(
                &Route::Memory {
                    project: Some(uuid::Uuid::new_v4())
                }
            )
        );
        for command in [
            Command::Palette,
            Command::ToggleSidebar,
            Command::Run(Action::Appearance),
            Command::Run(Action::Task(Task::Import)),
        ] {
            assert!(!command.changes_page(&home), "{command:?}");
        }
    }

    #[test]
    fn every_shortcut_names_a_physical_key() {
        for platform in [Platform::Mac, Platform::Other] {
            for (command, shortcut) in commands(&bar(platform)) {
                if let Some(shortcut) = shortcut {
                    assert!(shortcut.key.code().is_some(), "{command:?}: {shortcut:?}");
                }
            }
        }
    }

    #[test]
    fn menus_never_end_or_start_with_a_separator() {
        fn check(menu: &Menu) {
            assert_ne!(menu.items.first(), Some(&Item::Separator), "{}", menu.title);
            assert_ne!(menu.items.last(), Some(&Item::Separator), "{}", menu.title);
            for window in menu.items.windows(2) {
                assert!(
                    !(window[0] == Item::Separator && window[1] == Item::Separator),
                    "{}",
                    menu.title
                );
            }
            for item in &menu.items {
                if let Item::Submenu(menu) = item {
                    check(menu);
                }
            }
        }
        for platform in [Platform::Mac, Platform::Other] {
            bar(platform).iter().for_each(check);
        }
    }
}
