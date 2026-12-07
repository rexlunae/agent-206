//! Workspace navigation: primary pages, recent conversations, the
//! workbench and control pages.
use crate::{State, route::Route};
use fc_dioxus::prelude::*;

/// How many recent conversations the sidebar lists.
const RECENT: usize = 12;

#[component]
pub(super) fn Sidebar() -> Element {
    let state = use_context::<State>();
    let route = use_route::<Route>();
    let snapshot = state.data.read();
    let [primary, workbench, control] = Route::navigation();
    let waiting = crate::inbox::count(&snapshot);
    rsx! { NavSidebar { class: "a206-sidebar", label: name!("Workspace navigation"), title: rsx! { "Workspace" }, collapsible: false,
        div { class: "a206-nav-group",
            for item in primary {
                NavItem { current: item.is_current(&route), href: item.to_string(), icon: item.icon(), "{item.label()}"
                    if item == (Route::Inbox {}) && waiting > 0 { Badge { tone: BadgeTone::Warning, "{waiting}" } }
                }
            }
        }
        div { class: "a206-nav-group",
            NavHeading { "Conversations" }
            if snapshot.threads.is_empty() { Text { tone: TextTone::Muted, "No conversations" } }
            for thread in snapshot.threads.iter().rev().take(RECENT) {
                { let id = thread.id; rsx! {
                    NavItem { key: "{id}", current: matches!(route, Route::Chat { id: current, .. } if current == id),
                        href: Route::Chat { id, split: None, message: None }.to_string(),
                        icon: if thread.parent.is_some() { IconName::ArrowEnd } else { IconName::Sparkles },
                        span { class: "a206-nav-title", "{thread.title}" } Badge { tone: BadgeTone::Accent, "{thread.mode.label()}" }
                    }
                } }
            }
            if snapshot.threads.len() > RECENT {
                LinkButton { size: ButtonSize::Sm, variant: ButtonVariant::Ghost, href: Route::Conversations {}.to_string(), "View all {snapshot.threads.len()} conversations" }
            }
        }
        div { class: "a206-nav-group",
            NavHeading { "Workbench" }
            for item in workbench {
                NavItem { current: item.is_current(&route), href: item.to_string(), icon: item.icon(), "{item.label()}" }
            }
        }
        div { class: "a206-sidebar-footer a206-nav-group",
            NavList { for item in control {
                NavLink { label: item.label(), href: item.to_string(), icon: rsx! { Icon { name: item.icon(), size: IconSize::Sm } },
                    current: if route == item { NavCurrent::Page } else if route.is_settings() { NavCurrent::Section } else { NavCurrent::No }
                }
            } }
        }
    } }
}

/// One sidebar link with its icon, marked while `current`.
#[component]
fn NavItem(current: bool, href: String, icon: IconName, children: Element) -> Element {
    rsx! {
        LinkButton { variant: ButtonVariant::Ghost, size: ButtonSize::Sm, class: if current { "a206-nav-active" } else { "" }, href,
            Icon { name: icon, size: IconSize::Sm } {children}
        }
    }
}
