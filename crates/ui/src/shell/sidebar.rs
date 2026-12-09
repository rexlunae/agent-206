//! Workspace navigation: the areas of the app, grouped, with what needs the
//! user counted beside them. Its length is fixed: conversations are listed
//! in the Chat area, never here, so no link moves as work accumulates.
use crate::{State, route::Route, use_snapshot};
use a206_core::{RunState, Snapshot};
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

/// The main menu. Beside an area that brings a list of its own, Chat and
/// Settings, it starts as its icon rail, so that list is the only wide
/// column on the left; everywhere else it starts wide. The toggle changes
/// the width for the kind of area being shown, and each is remembered.
#[component]
pub(super) fn Sidebar() -> Element {
    let state = use_context::<State>();
    let route = use_route::<Route>();
    let counts = use_snapshot(counts);
    let Counts { waiting, running } = *counts.read();
    let connected = (state.connected)();
    let wide = use_signal(|| true);
    let beside_a_list = use_signal(|| false);
    let mut expanded = if route.brings_a_list() {
        beside_a_list
    } else {
        wide
    };
    let on_gateway = route == (Route::Gateway {});
    rsx! { NavSidebar { label: name!("Workspace navigation"), toggle_label: name!("Navigation sidebar"), compact: true,
        expanded: ReadSignal::from(expanded), ontoggle: move |open| expanded.set(open),
        title: rsx! { Cluster { tag: HtmlTag::Span, inline: true, gap: ClusterGap::S2, img { src: asset!("/assets/agent206.svg"), alt: "", width: "26", height: "26" } "Agent 206" } },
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
            NavLink { label: Route::Settings {}.label(), href: Route::Settings {}.to_string(),
                icon: rsx! { Icon { name: Route::Settings {}.icon(), size: IconSize::Sm } },
                current: if route == (Route::Settings {}) { NavCurrent::Page } else if route.is_settings() { NavCurrent::Section } else { NavCurrent::No }
            }
        }
        GatewayStatus { connected, current: on_gateway }
        SignOut {}
    } }
}

/// The way to the gateway's page, which says whether the gateway answers, in
/// color wherever the user is: green while it does. In the rail the dot alone
/// says it. Chosen from the sidebar as a drawer, it closes the drawer, as the
/// menu's links do.
#[component]
fn GatewayStatus(connected: bool, current: bool) -> Element {
    let dismiss = use_nav_dismiss();
    // As the sidebar is drawn now: an open drawer has room for the words.
    let rail = use_nav_rail();
    let gateway = if connected {
        "Gateway connected"
    } else {
        "Gateway offline"
    };
    rsx! {
        Cluster { justify: if rail { ClusterJustify::Center } else { ClusterJustify::Start },
            LinkButton { size: ButtonSize::Sm, href: Route::Gateway {}.to_string(),
                variant: if current { ButtonVariant::Secondary } else { ButtonVariant::Ghost },
                aria_current: current.then_some("page"),
                aria_label: rail.then_some(gateway), title: rail.then_some(gateway),
                onclick: move |_| dismiss(()),
                Badge { tone: if connected { BadgeTone::Success } else { BadgeTone::Warning }, dot: true,
                    if !rail { "{gateway}" }
                }
            }
        }
    }
}
