//! Workspace navigation: the areas of the app, grouped, with what needs the
//! user counted beside them. Its length is fixed: conversations are listed
//! in the Chat area, never here, so no link moves as work accumulates.
use crate::{State, dispatch, route::Route, use_snapshot};
use a206_core::{Command, Mode, RunState, Snapshot};
use fc_dioxus::prelude::*;

#[cfg(target_arch = "wasm32")]
use crate::sign_in::SignOut;
/// Signing out is offered only by web servers that sign browsers in.
#[cfg(not(target_arch = "wasm32"))]
#[component]
fn SignOut() -> Element {
    rsx! {}
}

/// What the sidebar counts from the snapshot. It renders again only when a
/// count changes, not with every reply that streams into a conversation.
#[derive(Debug, PartialEq)]
struct Counts {
    /// Approvals and questions waiting on the user.
    waiting: usize,
    /// Conversations whose reply is running.
    running: usize,
}

fn counts(snapshot: &Snapshot) -> Counts {
    Counts {
        waiting: crate::inbox::count(snapshot),
        running: snapshot
            .threads
            .iter()
            .filter(|thread| thread.state == RunState::Running)
            .count(),
    }
}

/// `palette` opens the command palette.
#[component]
pub(super) fn Sidebar(palette: Signal<bool>) -> Element {
    let state = use_context::<State>();
    let route = use_route::<Route>();
    let counts = use_snapshot(counts);
    let Counts { waiting, running } = *counts.read();
    let connected = (state.connected)();
    rsx! { NavSidebar { class: "a206-sidebar", label: name!("Workspace navigation"), toggle_label: name!("Navigation sidebar"),
        title: rsx! { span { class: "a206-brand", img { src: asset!("/assets/agent206.svg"), alt: "", width: "26", height: "26" } "Agent 206" } },
        div { class: "a206-nav-actions",
            Button { size: ButtonSize::Sm, variant: ButtonVariant::Primary, title: "New chat",
                availability: Availability::enabled_when(state.ready()),
                onclick: move |_| dispatch(state, Command::CreateThread { title: "New conversation".into(), mode: Mode::Chat }),
                Icon { name: IconName::Plus, size: IconSize::Sm } span { class: "a206-nav-text", "New chat" } }
            Button { size: ButtonSize::Sm, variant: ButtonVariant::Secondary, title: "Go to a page or conversation, or run an action · Ctrl+K",
                aria_keyshortcuts: "Control+K Meta+K",
                onclick: move |_| palette.set(true),
                Icon { name: IconName::Search, size: IconSize::Sm } span { class: "a206-nav-text", "Search" } Kbd { class: "a206-nav-keys", "Ctrl K" } }
        }
        for section in Route::navigation() {
            div { key: "{section.heading:?}", class: "a206-nav-section",
                if let Some(heading) = section.heading { NavHeading { "{heading}" } }
                NavList { for item in section.items {
                    NavLink { key: "{item}", label: item.label(), href: item.to_string(),
                        icon: rsx! { Icon { name: item.icon(), size: IconSize::Sm } },
                        current: item.current_for(&route),
                        meta: match item {
                            Route::Inbox {} if waiting > 0 => Some(rsx! { "{waiting}" }),
                            Route::Running {} if running > 0 => Some(rsx! { "{running}" }),
                            _ => None,
                        }
                    }
                } }
            }
        }
        NavFooter {
            NavLink { label: "Gateway", href: Route::Gateway {}.to_string(),
                icon: rsx! { Icon { name: Route::Gateway {}.icon(), size: IconSize::Sm } },
                current: Route::Gateway {}.current_for(&route),
                meta: rsx! { Badge { tone: if connected { BadgeTone::Success } else { BadgeTone::Warning }, dot: true, if connected { "Connected" } else { "Offline" } } }
            }
            NavLink { label: Route::Settings {}.label(), href: Route::Settings {}.to_string(),
                icon: rsx! { Icon { name: Route::Settings {}.icon(), size: IconSize::Sm } },
                current: if route == (Route::Settings {}) { NavCurrent::Page } else if route.is_settings() && route != (Route::Gateway {}) { NavCurrent::Section } else { NavCurrent::No }
            }
        }
        SignOut {}
    } }
}
