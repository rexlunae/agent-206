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
    // Held here, so the actions below can fold to icons with the rail.
    let mut expanded = use_signal(|| true);
    let new_chat = move |_| {
        dispatch(
            state,
            Command::CreateThread {
                title: "New conversation".into(),
                mode: Mode::Chat,
            },
        )
    };
    rsx! { NavSidebar { label: name!("Workspace navigation"), toggle_label: name!("Navigation sidebar"), compact: true,
        expanded: ReadSignal::from(expanded), ontoggle: move |open| expanded.set(open),
        title: rsx! { Cluster { tag: HtmlTag::Span, inline: true, gap: ClusterGap::S2, img { src: asset!("/assets/agent206.svg"), alt: "", width: "26", height: "26" } "Agent 206" } },
        Stack { gap: StackGap::S1,
            if expanded() {
                Button { block: true, size: ButtonSize::Sm, variant: ButtonVariant::Primary,
                    availability: Availability::enabled_when(state.ready()), onclick: new_chat,
                    Icon { name: IconName::Plus, size: IconSize::Sm } "New chat" }
                Button { block: true, size: ButtonSize::Sm, variant: ButtonVariant::Secondary, title: "Go to a page or conversation, or run an action · Ctrl+K",
                    aria_keyshortcuts: "Control+K Meta+K",
                    onclick: move |_| palette.set(true),
                    Icon { name: IconName::Search, size: IconSize::Sm } "Search" Kbd { "Ctrl K" } }
            } else {
                IconButton { icon: IconName::Plus, label: name!("New chat"), title: "New chat", size: ButtonSize::Sm, variant: ButtonVariant::Primary,
                    availability: Availability::enabled_when(state.ready()), onclick: new_chat }
                IconButton { icon: IconName::Search, label: name!("Search"), title: "Go to a page or conversation, or run an action · Ctrl+K",
                    size: ButtonSize::Sm, variant: ButtonVariant::Secondary, aria_keyshortcuts: "Control+K Meta+K",
                    onclick: move |_| palette.set(true) }
            }
        }
        for section in Route::navigation() {
            Stack { key: "{section.heading:?}", gap: StackGap::S0,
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
                meta: rsx! { if connected { "Connected" } else { "Offline" } }
            }
            NavLink { label: Route::Settings {}.label(), href: Route::Settings {}.to_string(),
                icon: rsx! { Icon { name: Route::Settings {}.icon(), size: IconSize::Sm } },
                current: if route == (Route::Settings {}) { NavCurrent::Page } else if route.is_settings() { NavCurrent::Section } else { NavCurrent::No }
            }
        }
        SignOut {}
    } }
}
