//! The top bar: brand, history, the current page and workspace actions.
use crate::{State, dispatch, route::Route};
use a206_core::{Command, Mode};
use fc_dioxus::prelude::*;

#[cfg(target_arch = "wasm32")]
use crate::sign_in::SignOut;
/// Signing out is offered only by web servers that sign browsers in.
#[cfg(not(target_arch = "wasm32"))]
#[component]
fn SignOut() -> Element {
    rsx! {}
}

/// `palette` opens the command palette; `navigable` while workspace pages
/// show rather than sign-in or setup.
#[component]
pub(super) fn Header(palette: Signal<bool>, navigable: bool) -> Element {
    let state = use_context::<State>();
    let route = use_route::<Route>();
    let workspace = if navigable {
        Availability::Enabled
    } else {
        Availability::Disabled
    };
    rsx! { header { class: "a206-topbar",
        div { class: "a206-brand", img { src: asset!("/assets/agent206.svg"), alt: "", width: "34", height: "34" } "Agent 206" }
        Cluster {
            IconButton { icon: IconName::ArrowStart, label: name!("Go back"), size: ButtonSize::Sm, variant: ButtonVariant::Ghost,
                availability: if state.navigator.can_go_back() { Availability::Enabled } else { Availability::Disabled },
                onclick: move |_| state.navigator.go_back() }
            IconButton { icon: IconName::ArrowEnd, label: name!("Go forward"), size: ButtonSize::Sm, variant: ButtonVariant::Ghost,
                availability: if state.navigator.can_go_forward() { Availability::Enabled } else { Availability::Disabled },
                onclick: move |_| state.navigator.go_forward() }
            Badge { tone: BadgeTone::Accent, "{route.label()}" }
            Button { size: ButtonSize::Sm, variant: ButtonVariant::Ghost, title: "Go to a page or conversation, or run an action · Ctrl+K",
                aria_keyshortcuts: "Control+K Meta+K", availability: workspace.clone(),
                onclick: move |_| palette.set(true),
                Icon { name: IconName::Search, size: IconSize::Sm } "Go to…" }
            LinkButton { size: ButtonSize::Sm, variant: ButtonVariant::Ghost, href: Route::Gateway {}.to_string(), Icon { name: Route::Gateway {}.icon() } "Gateway" }
            Button { size: ButtonSize::Sm, variant: ButtonVariant::Ghost, aria_haspopup: "dialog", availability: workspace,
                onclick: move |_| { let mut open = state.appearance; open.set(true); }, Icon { name: IconName::Settings } "Theme" }
            SignOut {}
            Button { size: ButtonSize::Sm, variant: ButtonVariant::Primary, availability: if state.ready() { Availability::Enabled } else { Availability::Disabled }, onclick: move |_| dispatch(state, Command::CreateThread { title: "New conversation".into(), mode: Mode::Chat }), "+ New chat" }
        }
    } }
}
