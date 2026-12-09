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

/// The main menu's two widths: on ordinary pages, and beside an area that
/// brings a list of its own. Each is remembered on its own.
#[derive(Clone, Copy)]
pub(crate) struct NavWidths {
    wide: Signal<bool>,
    beside_a_list: Signal<bool>,
}

impl NavWidths {
    pub(crate) fn new() -> Self {
        Self {
            wide: Signal::new(true),
            beside_a_list: Signal::new(false),
        }
    }
    /// Whether the menu is open out on `route`, as a signal the toggle sets.
    fn on(self, route: &Route) -> Signal<bool> {
        if route.brings_a_list() {
            self.beside_a_list
        } else {
            self.wide
        }
    }
    /// Folds the menu shown on `route` to its rail, or opens it out.
    #[cfg_attr(not(feature = "desktop"), allow(dead_code))]
    pub(crate) fn toggle(self, route: &Route) {
        self.on(route).toggle();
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
    let mut expanded = use_context::<NavWidths>().on(&route);
    let show_settings_button = !crate::menu::has_system_menu();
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
            if show_settings_button {
                li { SettingsButton {} }
            }
            li { GatewayStatus { connected } }
        }
        SignOut {}
    } }
}

/// Settings dialog trigger shown in the sidebar footer when no native system
/// menu bar is present (web and TUI).
#[component]
fn SettingsButton() -> Element {
    let dismiss = use_nav_dismiss();
    let rail = use_nav_rail();
    let overlays = crate::overlays::Overlays::listener();
    let active = overlays.is_some_and(|o| o.settings().is_some());
    rsx! {
        Cluster { justify: if rail { ClusterJustify::Center } else { ClusterJustify::Start },
            Button {
                id: "sidebar-settings-button",
                size: ButtonSize::Sm,
                variant: if active { ButtonVariant::Secondary } else { ButtonVariant::Ghost },
                aria_haspopup: "dialog",
                aria_label: rail.then_some("Settings"),
                title: rail.then_some("Settings"),
                onclick: move |_| {
                    dismiss(());
                    if let Some(overlays) = overlays {
                        overlays.open_settings(crate::overlays::SettingsSection::General);
                    }
                },
                Icon { name: IconName::Settings, size: IconSize::Sm }
                if !rail { "Settings" }
            }
        }
    }
}

/// Opens the Gateway section of Settings while showing whether the gateway
/// answers, in color wherever the user is: green while it does. In the rail
/// the dot alone says it. Chosen from the sidebar as a drawer, it closes the
/// drawer, as the menu's links do.
#[component]
fn GatewayStatus(connected: bool) -> Element {
    let dismiss = use_nav_dismiss();
    // As the sidebar is drawn now: an open drawer has room for the words.
    let rail = use_nav_rail();
    let overlays = crate::overlays::Overlays::listener();
    let active =
        overlays.is_some_and(|o| o.settings() == Some(crate::overlays::SettingsSection::Gateway));
    let gateway = if connected {
        "Gateway connected"
    } else {
        "Gateway offline"
    };
    rsx! {
        Cluster { justify: if rail { ClusterJustify::Center } else { ClusterJustify::Start },
            Button {
                id: "sidebar-gateway-status",
                size: ButtonSize::Sm,
                variant: if active { ButtonVariant::Secondary } else { ButtonVariant::Ghost },
                aria_haspopup: "dialog",
                aria_label: rail.then_some(gateway),
                title: rail.then_some(gateway),
                onclick: move |_| {
                    dismiss(());
                    if let Some(overlays) = overlays {
                        overlays.open_settings(crate::overlays::SettingsSection::Gateway);
                    }
                },
                Badge { tone: if connected { BadgeTone::Success } else { BadgeTone::Warning }, dot: true,
                    if !rail { "{gateway}" }
                }
            }
        }
    }
}
