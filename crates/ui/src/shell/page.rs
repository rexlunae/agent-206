//! The frame every workspace page sits in: one title bar, then the page's
//! scrolling content. A view has exactly one bar; nothing above or below it
//! repeats where the user is. The layout is fc-dioxus's `Page`; this module
//! adds what every view of this app has: its icon and its history buttons.
use crate::{State, route::Route};
use fc_dioxus::prelude::*;

/// A view: its only title bar (history, what the view is, its actions) over
/// its content.
///
/// `detail` sits after the title, for state such as a badge; `actions` are
/// the view's own commands at the far end. `fill` hands the whole body to
/// content that lays itself out, such as a conversation.
#[component]
pub(crate) fn View(
    icon: IconName,
    title: String,
    #[props(default)] detail: Option<Element>,
    #[props(default)] actions: Option<Element>,
    #[props(default)] fill: bool,
    children: Element,
) -> Element {
    rsx! { Page { title: Clipped::lines(title, 1), accent: true, fill,
        mark: rsx! { Icon { name: icon, size: IconSize::Sm } },
        nav: rsx! { History {} },
        detail, actions,
        {children}
    } }
}

/// Back and forward through the pages visited, as the desktop window has no
/// browser toolbar.
#[component]
fn History() -> Element {
    let state = use_context::<State>();
    // Subscribes to navigation, which is what changes where history can go.
    let _route = use_route::<Route>();
    rsx! {
        IconButton { icon: IconName::ArrowStart, label: name!("Go back"), size: ButtonSize::Sm, variant: ButtonVariant::Ghost,
            availability: Availability::enabled_when(state.navigator.can_go_back()),
            onclick: move |_| state.navigator.go_back() }
        IconButton { icon: IconName::ArrowEnd, label: name!("Go forward"), size: ButtonSize::Sm, variant: ButtonVariant::Ghost,
            availability: Availability::enabled_when(state.navigator.can_go_forward()),
            onclick: move |_| state.navigator.go_forward() }
    }
}

/// The centred column of a page's sections.
#[component]
pub(crate) fn PageColumn(children: Element) -> Element {
    rsx! { PageContent { class: "a206-page", {children} } }
}

/// A page: its bar, a line saying what the page is for, and its content.
#[component]
pub(crate) fn PageFrame(
    icon: IconName,
    title: String,
    description: String,
    #[props(default)] actions: Option<Element>,
    children: Element,
) -> Element {
    rsx! { View { icon, title, actions,
        PageColumn {
            PageLead { "{description}" }
            {children}
        }
    } }
}
