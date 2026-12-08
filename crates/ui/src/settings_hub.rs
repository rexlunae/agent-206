//! The Settings area: its pages listed in a pane beside the one that is
//! open, the way the Chat area lists conversations.
use crate::{PageFrame, State, route::Route};
use fc_dioxus::prelude::*;

/// A titled group of settings pages.
pub(crate) struct SettingsSection {
    title: &'static str,
    pub(crate) items: Vec<Route>,
}

/// The settings pages in their groups, as the pane, the command palette and
/// the page checks list them. The area's own page, General, comes first in
/// the pane and is not among them.
pub(crate) fn sections() -> [SettingsSection; 2] {
    use Route::*;
    [
        SettingsSection {
            title: "Connections & services",
            items: vec![Providers {}, Messengers {}, Joshua {}],
        },
        SettingsSection {
            title: "Permissions & security",
            items: vec![Tools {}, Security {}],
        },
    ]
}

/// The Settings area's layout: the pane of settings pages, then the page.
#[component]
pub(crate) fn SettingsArea() -> Element {
    let shown = use_route::<Route>();
    let link = |route: Route, label: &'static str| {
        let current = if route == shown {
            NavCurrent::Page
        } else {
            NavCurrent::No
        };
        rsx! { NavLink { key: "{route}", label, href: route.to_string(), current,
            icon: rsx! { Icon { name: route.icon(), size: IconSize::Sm } },
        } }
    };
    rsx! { AppColumns {
        NavSidebar { label: name!("Settings pages"), title: rsx! { "Settings" }, collapsible: false, compact: true,
            NavList { {link(Route::Settings {}, "General")} }
            for section in sections() {
                Stack { key: "{section.title}", gap: StackGap::S0,
                    NavHeading { "{section.title}" }
                    NavList { for route in section.items { {link(route.clone(), route.label())} } }
                }
            }
        }
        AppMain { Outlet::<Route> {} }
    } }
}

/// General settings: what applies to this app as a whole, and the way to
/// the pages that are not settings but are looked for here.
#[component]
pub(crate) fn Settings() -> Element {
    let state = use_context::<State>();
    let tasks = crate::tasks::Tasks::listener();
    rsx! { PageFrame { icon: IconName::Settings, title: "General",
        description: "How this app looks, the gateway it is connected to, and setting it up.",
        GridAuto {
            Shortcut { icon: IconName::Sun, title: "Appearance", note: "Design, palette, color scheme and contrast.",
                Button { variant: ButtonVariant::Secondary, aria_haspopup: "dialog",
                    onclick: move |_| { let mut open = state.appearance; open.set(true); },
                    "Change appearance"
                }
            }
            Shortcut { icon: Route::Gateway {}.icon(), title: "Gateway", note: "The gateway's connection, process and service health.",
                LinkButton { variant: ButtonVariant::Secondary, href: Route::Gateway {}.to_string(), "Open Gateway" }
            }
            Shortcut { icon: IconName::Check, title: "Get started", note: "The vault, an authenticator, pairing and a model provider, one step at a time.",
                Button { variant: ButtonVariant::Secondary, aria_haspopup: "dialog",
                    onclick: move |_| crate::tasks::open(tasks, crate::tasks::Task::GetStarted), "Open setup" }
            }
            Shortcut { icon: IconName::Download, title: "Import", note: "Connections and messengers from RustyClaw, Claude Code or Codex.",
                Button { variant: ButtonVariant::Secondary, aria_haspopup: "dialog",
                    onclick: move |_| crate::tasks::open(tasks, crate::tasks::Task::Import), "Import settings" }
            }
        }
    } }
}

/// One thing General offers: what it is, and the control that opens it.
#[component]
fn Shortcut(icon: IconName, title: &'static str, note: &'static str, children: Element) -> Element {
    rsx! { Card {
        CardHeader { CardTitle { Cluster { Icon { name: icon, size: IconSize::Sm } "{title}" } } }
        CardBody { Text { tone: TextTone::Muted, "{note}" } }
        CardFooter { {children} }
    } }
}
