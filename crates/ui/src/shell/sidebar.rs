//! Workspace navigation: primary pages, recent conversations, the
//! workbench and control pages.
use crate::{route::Route, use_snapshot};
use a206_core::Snapshot;
use fc_dioxus::prelude::*;
use uuid::Uuid;

/// How many recent conversations the sidebar lists.
const RECENT: usize = 12;

/// What the sidebar shows from the snapshot. It renders again only when this
/// changes, not with every reply that streams into a conversation.
#[derive(Debug, PartialEq)]
struct Listed {
    /// Approvals and questions waiting on the user.
    waiting: usize,
    /// The newest conversations, newest first.
    recent: Vec<Recent>,
    /// How many conversations there are.
    total: usize,
}

#[derive(Debug, PartialEq)]
struct Recent {
    id: Uuid,
    title: String,
    mode: &'static str,
    /// A subagent's conversation, which its delegator started.
    delegated: bool,
}

fn listed(snapshot: &Snapshot) -> Listed {
    Listed {
        waiting: crate::inbox::count(snapshot),
        recent: snapshot
            .threads
            .iter()
            .rev()
            .take(RECENT)
            .map(|thread| Recent {
                id: thread.id,
                title: thread.title.clone(),
                mode: thread.mode.label(),
                delegated: thread.parent.is_some(),
            })
            .collect(),
        total: snapshot.threads.len(),
    }
}

#[component]
pub(super) fn Sidebar() -> Element {
    let route = use_route::<Route>();
    let listed = use_snapshot(listed);
    let listed = listed.read();
    let Listed {
        waiting,
        recent,
        total,
    } = &*listed;
    let waiting = *waiting;
    let [primary, workbench, control] = Route::navigation();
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
            if *total == 0 { Text { tone: TextTone::Muted, "No conversations" } }
            for thread in recent {
                { let id = thread.id; rsx! {
                    NavItem { key: "{id}", current: matches!(route, Route::Chat { id: current, .. } if current == id),
                        href: Route::Chat { id, split: None, message: None }.to_string(),
                        icon: if thread.delegated { IconName::ArrowEnd } else { IconName::Sparkles },
                        span { class: "a206-nav-title", "{thread.title}" } Badge { tone: BadgeTone::Accent, "{thread.mode}" }
                    }
                } }
            }
            if *total > RECENT {
                LinkButton { size: ButtonSize::Sm, variant: ButtonVariant::Ghost, href: Route::Conversations {}.to_string(), "View all {total} conversations" }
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
