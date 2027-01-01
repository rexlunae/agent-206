//! The app's menus and shortcuts. macOS shows the menus in the system's menu
//! bar, laid out as its apps do; elsewhere they open from the top of the
//! rail. Both hold every page of the rail and everything in
//! [`crate::act`], so nothing is reachable only by knowing where it is.
use crate::Quit;
use crate::act::{Act, New, Now, OfVault, Talk};
use crate::app::Workspace;
use crate::pages::Shell;
use crate::places::{Place, RAIL, Section};
use crate::ui;
use a206_core::GatewayAction;
use gpui_kit::component::input;
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::prelude::*;
use gpui_kit::{
    Action, App, Context, KeyBinding, Keystroke, MenuItem, OsAction, SharedString, SystemMenuType,
    Window, actions, div,
};

/// Do something from a shortcut or the system's menu bar.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(namespace = agent206, no_json, no_register)]
struct Run(Act);

actions!(
    agent206,
    [
        CloseWindow,
        FullScreen,
        Hide,
        HideOthers,
        Minimize,
        ShowAll,
        Zoom
    ]
);

/// A key held with ⌘ on macOS and with Ctrl elsewhere, in gpui's words.
macro_rules! with_main {
    ($key:literal) => {
        if cfg!(target_os = "macos") {
            concat!("cmd-", $key)
        } else {
            concat!("ctrl-", $key)
        }
    };
}

fn shortcuts() -> Vec<(&'static str, Act)> {
    let fixed = [
        (with_main!("k"), Act::Search),
        (with_main!("n"), Act::New(New::Chat)),
        (with_main!(","), Act::Go(Place::Settings(Section::General))),
        (with_main!("\\"), Act::ToggleSidebar),
    ];
    let first = [with_main!("1"), with_main!("2"), with_main!("3")]
        .into_iter()
        .zip(RAIL[0].places)
        .map(|(keys, place)| (keys, Act::Go(*place)));
    fixed.into_iter().chain(first).collect()
}

/// The keys that do `act`, as the platform writes them.
pub fn keys(act: &Act) -> Option<SharedString> {
    let (keys, _) = shortcuts().into_iter().find(|(_, does)| does == act)?;
    Keystroke::parse(keys)
        .ok()
        .map(|keystroke| Kbd::format(&keystroke).into())
}

/// Have the shortcuts and the system's menus act on the window of `cx`.
pub fn register(window: &Window, cx: &mut Context<Workspace>) {
    let bound = shortcuts()
        .into_iter()
        .map(|(keys, act)| KeyBinding::new(keys, Run(act), None));
    cx.bind_keys(bound);
    if cfg!(target_os = "macos") {
        cx.bind_keys([
            KeyBinding::new("cmd-h", Hide, None),
            KeyBinding::new("alt-cmd-h", HideOthers, None),
            KeyBinding::new("cmd-m", Minimize, None),
            KeyBinding::new("cmd-w", CloseWindow, None),
            KeyBinding::new("ctrl-cmd-f", FullScreen, None),
        ]);
    }
    let (workspace, handle) = (cx.entity().downgrade(), window.window_handle());
    let act = move |run: &Run, cx: &mut App| {
        let (workspace, act) = (workspace.clone(), run.0.clone());
        // The window is busy with the key that asked.
        cx.defer(move |cx| {
            handle
                .update(cx, |_, window, cx| {
                    workspace
                        .update(cx, |workspace, cx| workspace.act(act, window, cx))
                        .ok();
                })
                .ok();
        });
    };
    // The app's own actions, not the view's.
    let app: &mut App = cx;
    app.on_action(act)
        .on_action(|_: &Hide, cx| cx.hide())
        .on_action(|_: &HideOthers, cx| cx.hide_other_apps())
        .on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    let to_window = move |does: fn(&mut Window), cx: &mut App| {
        cx.defer(move |cx| {
            handle.update(cx, |_, window, _| does(window)).ok();
        });
    };
    app.on_action(move |_: &CloseWindow, cx| to_window(Window::remove_window, cx))
        .on_action(move |_: &FullScreen, cx| to_window(|window| window.toggle_fullscreen(), cx))
        .on_action(move |_: &Minimize, cx| to_window(|window| window.minimize_window(), cx))
        .on_action(move |_: &Zoom, cx| to_window(|window| window.zoom_window(), cx));
}

/// What the system does itself, or the window.
#[derive(Debug, Clone, Copy, PartialEq)]
enum System {
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
    Services,
    Hide,
    HideOthers,
    ShowAll,
    Minimize,
    Zoom,
    FullScreen,
    CloseWindow,
    Quit,
}

#[derive(Debug, Clone, PartialEq)]
enum Item {
    Act(Act),
    System(System),
    Line,
    Menu(Menu),
}

#[derive(Debug, Clone, PartialEq)]
struct Menu {
    name: &'static str,
    items: Vec<Item>,
}

fn menu(name: &'static str, items: Vec<Item>) -> Menu {
    Menu { name, items }
}

fn new() -> Vec<Item> {
    let mut items = vec![];
    for new in New::ALL {
        if matches!(new, New::Provider | New::Environment) {
            items.push(Item::Line);
        }
        items.push(Item::Act(Act::New(new)));
    }
    items
}

fn conversation() -> Vec<Item> {
    let mut items = vec![];
    for talk in Talk::ALL {
        if matches!(talk, Talk::Details | Talk::Archive) {
            items.push(Item::Line);
        }
        items.push(Item::Act(Act::Talk(talk)));
    }
    items
}

/// Every page of the rail, in its groups.
fn go() -> Vec<Item> {
    let groups = RAIL.iter().map(|group| {
        let places = group.places.iter();
        places.map(|place| Item::Act(Act::Go(*place))).collect()
    });
    let groups: Vec<Vec<Item>> = groups.collect();
    groups.join(&Item::Line)
}

fn settings() -> Vec<Item> {
    let mut items = vec![];
    let mut group = Section::ALL[0].group();
    for section in Section::ALL {
        if section.group() != group {
            group = section.group();
            items.push(Item::Line);
        }
        items.push(Item::Act(Act::Go(Place::Settings(section))));
    }
    items
}

/// Running the gateway, the profile's others, and the vault. What rarely
/// makes sense shows only when it does.
fn gateway(now: &Now) -> Vec<Item> {
    let usual = [
        GatewayAction::Start,
        GatewayAction::Restart,
        GatewayAction::RestartWhenIdle,
        GatewayAction::Stop,
    ];
    let rare = [GatewayAction::Reconnect, GatewayAction::CancelRestart];
    let rare = rare.map(Act::Gateway).into_iter();
    let mut items: Vec<Item> = usual
        .map(Act::Gateway)
        .into_iter()
        .chain(rare.filter(|act| now.allows(act)))
        .map(Item::Act)
        .collect();
    items.push(Item::Line);
    items.extend(now.others.iter().cloned().map(Act::Switch).map(Item::Act));
    items.push(Item::Act(Act::AddGateway));
    let vault = [OfVault::Create, OfVault::Unlock, OfVault::Lock].map(Act::Vault);
    if let Some(vault) = vault.into_iter().find(|act| now.allows(act)) {
        items.extend([Item::Line, Item::Act(vault)]);
    }
    if !now.environments.is_empty() {
        items.push(Item::Line);
        let open = now.environments.iter();
        items.extend(open.map(|(id, ..)| Item::Act(Act::Environment(*id))));
        items.push(Item::Act(Act::LockEnvironments));
    }
    items.push(Item::Act(Act::LockThis));
    items
}

/// `items` without what this window never has, and without the lines and
/// menus that leaves empty.
fn kept(items: Vec<Item>, now: &Now) -> Vec<Item> {
    let mut kept: Vec<Item> = vec![];
    for item in items {
        match item {
            Item::Act(act) if !now.has(&act) => {}
            Item::Line if matches!(kept.last(), None | Some(Item::Line)) => {}
            Item::Menu(of) => {
                let items = self::kept(of.items, now);
                if !items.is_empty() {
                    kept.push(Item::Menu(Menu { items, ..of }));
                }
            }
            item => kept.push(item),
        }
    }
    if kept.last() == Some(&Item::Line) {
        kept.pop();
    }
    kept
}

/// What the menu of [`gateway`] is called.
fn gateway_name(now: &Now) -> &'static str {
    if now.sealed { "Environment" } else { "Gateway" }
}

/// The menu bar of macOS, left to right.
fn bar(now: &Now) -> Vec<Menu> {
    use Item::{Act as A, Line, System as S};
    let mut file = new();
    file.extend([Line, A(Act::Import), Line, S(System::CloseWindow)]);
    vec![
        menu(
            "Agent 206",
            vec![
                A(Act::About),
                Line,
                Item::Menu(menu("Settings", settings())),
                Line,
                S(System::Services),
                Line,
                S(System::Hide),
                S(System::HideOthers),
                S(System::ShowAll),
                Line,
                S(System::Quit),
            ],
        ),
        menu("File", file),
        menu(
            "Edit",
            vec![
                S(System::Undo),
                S(System::Redo),
                Line,
                S(System::Cut),
                S(System::Copy),
                S(System::Paste),
                S(System::SelectAll),
                Line,
                A(Act::Search),
            ],
        ),
        menu(
            "View",
            vec![A(Act::ToggleSidebar), Line, S(System::FullScreen)],
        ),
        menu("Go", go()),
        menu("Conversation", conversation()),
        menu(gateway_name(now), gateway(now)),
        menu("Window", vec![S(System::Minimize), S(System::Zoom)]),
        menu("Help", vec![A(Act::GetStarted)]),
    ]
}

/// The one menu other systems open from the rail.
fn single(now: &Now) -> Vec<Item> {
    use Item::{Act as A, Line, System as S};
    vec![
        A(Act::Search),
        Line,
        Item::Menu(menu("New", new())),
        Item::Menu(menu("Conversation", conversation())),
        Item::Menu(menu("Go", go())),
        Item::Menu(menu("Settings", settings())),
        Item::Menu(menu(gateway_name(now), gateway(now))),
        Line,
        A(Act::ToggleSidebar),
        S(System::FullScreen),
        Line,
        A(Act::Import),
        A(Act::GetStarted),
        A(Act::About),
        Line,
        S(System::Quit),
    ]
}

/// `label` as macOS writes its menus: every word but the small ones starts
/// with a capital.
fn title_case(label: &str) -> String {
    let small = ["a", "an", "and", "for", "in", "of", "the", "to", "when"];
    let words = label.split(' ').enumerate().map(|(at, word)| {
        let mut letters = word.chars();
        match letters.next() {
            Some(first) if at == 0 || !small.contains(&word) => {
                first.to_uppercase().chain(letters).collect()
            }
            _ => word.to_owned(),
        }
    });
    words.collect::<Vec<String>>().join(" ")
}

/// Put the menus of `now` in the system's menu bar.
pub fn show(now: &Now, cx: &App) {
    fn native(menu: Menu, now: &Now) -> gpui_kit::Menu {
        let items = menu.items.into_iter().map(|item| match item {
            Item::Line => MenuItem::separator(),
            Item::Menu(menu) => MenuItem::submenu(native(menu, now)),
            Item::System(system) => of_system(system),
            Item::Act(act) => {
                let label = match &act {
                    // A name stays as it is.
                    Act::Switch(_) | Act::Environment(_) => now.label(&act).to_string(),
                    act => title_case(&now.label(act)),
                };
                let allowed = now.allows(&act);
                MenuItem::action(label, Run(act)).disabled(!allowed)
            }
        });
        gpui_kit::Menu::new(menu.name).items(items)
    }
    let bar = kept(bar(now).into_iter().map(Item::Menu).collect(), now);
    cx.set_menus(bar.into_iter().filter_map(|item| match item {
        Item::Menu(menu) => Some(native(menu, now)),
        _ => None,
    }));
}

fn of_system(system: System) -> MenuItem {
    match system {
        System::Undo => MenuItem::os_action("Undo", input::Undo, OsAction::Undo),
        System::Redo => MenuItem::os_action("Redo", input::Redo, OsAction::Redo),
        System::Cut => MenuItem::os_action("Cut", input::Cut, OsAction::Cut),
        System::Copy => MenuItem::os_action("Copy", input::Copy, OsAction::Copy),
        System::Paste => MenuItem::os_action("Paste", input::Paste, OsAction::Paste),
        System::SelectAll => {
            MenuItem::os_action("Select All", input::SelectAll, OsAction::SelectAll)
        }
        System::Services => MenuItem::os_submenu("Services", SystemMenuType::Services),
        System::Hide => MenuItem::action("Hide Agent 206", Hide),
        System::HideOthers => MenuItem::action("Hide Others", HideOthers),
        System::ShowAll => MenuItem::action("Show All", ShowAll),
        System::Minimize => MenuItem::action("Minimize", Minimize),
        System::Zoom => MenuItem::action("Zoom", Zoom),
        System::FullScreen => MenuItem::action("Enter or Leave Full Screen", FullScreen),
        System::CloseWindow => MenuItem::action("Close Window", CloseWindow),
        System::Quit => MenuItem::action("Quit Agent 206", Quit),
    }
}

/// Fill the menu that opens from the rail.
pub fn fill(
    menu: PopupMenu,
    shell: &Shell,
    now: &Now,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    put(menu, kept(single(now), now), shell, now, window, cx)
}

fn put(
    mut menu: PopupMenu,
    items: Vec<Item>,
    shell: &Shell,
    now: &Now,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    for item in items {
        menu = match item {
            Item::Line => menu.separator(),
            Item::Menu(of) => {
                let (shell, now) = (shell.clone(), now.clone());
                menu.submenu(of.name, window, cx, move |menu, window, cx| {
                    put(menu, of.items.clone(), &shell, &now, window, cx)
                })
            }
            Item::Act(act) => {
                let entry = entry(now.label(&act), keys(&act)).disabled(!now.allows(&act));
                let shell = shell.clone();
                menu.item(entry.on_click(move |_, window, cx| {
                    shell.act(act.clone(), window, cx);
                }))
            }
            Item::System(System::Quit) => {
                menu.item(entry("Quit".into(), quits()).on_click(|_, _, cx| cx.quit()))
            }
            Item::System(System::FullScreen) => menu.item(
                ui::menu_item("Full screen").on_click(|_, window, _| window.toggle_fullscreen()),
            ),
            // The rest is only in the menu bar of macOS.
            Item::System(_) => menu,
        };
    }
    menu
}

fn quits() -> Option<SharedString> {
    let keystroke = Keystroke::parse(with_main!("q")).ok()?;
    Some(Kbd::format(&keystroke).into())
}

/// A menu entry with its shortcut beside it.
fn entry(label: SharedString, keys: Option<SharedString>) -> PopupMenuItem {
    let Some(keys) = keys else {
        return ui::menu_item(label);
    };
    let name = label.clone();
    PopupMenuItem::element(move |_, cx| {
        let selector = format!("menu:{label}");
        div()
            .debug_selector(move || selector)
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .child(label.clone())
            .child(ui::small(keys.clone(), cx))
    })
    .accessibility_label(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acts(items: &[Item]) -> Vec<Act> {
        let each = items.iter().flat_map(|item| match item {
            Item::Act(act) => vec![act.clone()],
            Item::Menu(menu) => acts(&menu.items),
            Item::System(_) | Item::Line => vec![],
        });
        each.collect()
    }

    #[test]
    fn a_menu_of_macos_capitalizes_all_but_the_small_words() {
        assert_eq!(title_case("Add an MCP server…"), "Add an MCP Server…");
        assert_eq!(title_case("Files & git"), "Files & Git");
        assert_eq!(title_case("the end"), "The End");
    }

    #[test]
    fn both_layouts_hold_every_page_and_everything_to_do() {
        let other = a206_core::Id::new_v4().simple().to_string();
        let now = Now::all(vec![other]);
        let bar: Vec<Item> = bar(&now).into_iter().map(Item::Menu).collect();
        for items in [bar, single(&now)] {
            let held = acts(&kept(items, &now));
            let rail = RAIL.iter().flat_map(|group| group.places);
            let sections = Section::ALL.map(Place::Settings);
            for place in rail.copied().chain(sections) {
                assert!(held.contains(&Act::Go(place)), "{place:?}");
            }
            for act in now.acts() {
                assert!(held.contains(&act), "{act:?}");
            }
            for (_, act) in shortcuts() {
                assert!(held.contains(&act), "{act:?} has a shortcut");
            }
            let mut once = held.clone();
            once.dedup();
            assert_eq!(once.len(), held.len());
        }
    }
}
