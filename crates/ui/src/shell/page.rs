//! The frame every workspace page sits in: one title bar, then the page's
//! scrolling content. A view has exactly one bar; nothing above or below it
//! repeats where the user is.
use crate::{State, route::Route};
use fc_dioxus::prelude::*;

/// A view's only title bar: history, what the view is, and its actions.
///
/// `parent` names the page this one belongs under, as a link back to it.
/// `detail` sits after the title, for state such as a badge; `actions` are
/// the view's own commands at the far end.
#[component]
pub(crate) fn PageBar(
    icon: IconName,
    title: String,
    #[props(default)] parent: Option<Route>,
    #[props(default)] detail: Option<Element>,
    #[props(default)] actions: Option<Element>,
) -> Element {
    rsx! { header { class: "a206-bar",
        History {}
        div { class: "a206-bar-lead",
            if let Some(parent) = parent {
                nav { class: "a206-bar-parent", aria_label: "Parent page",
                    LinkButton { size: ButtonSize::Sm, variant: ButtonVariant::Ghost, href: parent.to_string(), "{parent.label()}" }
                    Icon { name: IconName::ChevronEnd, size: IconSize::Sm }
                }
            }
            span { class: "a206-bar-icon", Icon { name: icon, size: IconSize::Sm } }
            h1 { class: "a206-bar-title", "{title}" }
            {detail}
        }
        if let Some(actions) = actions { div { class: "a206-bar-actions", {actions} } }
    } }
}

/// Back and forward through the pages visited, as the desktop window has no
/// browser toolbar.
#[component]
fn History() -> Element {
    let state = use_context::<State>();
    // Subscribes to navigation, which is what changes where history can go.
    let _route = use_route::<Route>();
    rsx! { div { class: "a206-bar-history",
        IconButton { icon: IconName::ArrowStart, label: name!("Go back"), size: ButtonSize::Sm, variant: ButtonVariant::Ghost,
            availability: Availability::enabled_when(state.navigator.can_go_back()),
            onclick: move |_| state.navigator.go_back() }
        IconButton { icon: IconName::ArrowEnd, label: name!("Go forward"), size: ButtonSize::Sm, variant: ButtonVariant::Ghost,
            availability: Availability::enabled_when(state.navigator.can_go_forward()),
            onclick: move |_| state.navigator.go_forward() }
    } }
}

/// A page: its bar, a line saying what the page is for, and its content.
/// A settings page names Settings as its parent.
#[component]
pub(crate) fn PageFrame(
    icon: IconName,
    title: String,
    description: String,
    #[props(default)] settings_child: bool,
    #[props(default)] actions: Option<Element>,
    children: Element,
) -> Element {
    rsx! { section { class: "a206-page",
        PageBar { icon, title, parent: settings_child.then_some(Route::Settings {}), actions }
        div { class: "a206-page-scroll", div { class: "a206-page-inner",
            Text { class: "a206-page-lead", tone: TextTone::Muted, "{description}" }
            {children}
        } }
    } }
}
