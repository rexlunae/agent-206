//! The frame every workspace page sits in: a header naming the page, then
//! the page's scrolling content. A view has exactly one header; nothing above
//! or below it repeats where the user is. The layout is fc-dioxus's `Page`;
//! this module adds what every view of this app has: its icon.
//!
//! An application, not a website: there are no back and forward buttons.
//! The sidebar reaches every page, and a page reaches what belongs to it.
use fc_dioxus::prelude::*;

/// A view: its only header (what the view is, its actions) over its content.
///
/// `detail` sits after the title, for state such as a badge; `actions` are
/// the view's own commands at the far end. `fill` hands the whole body to
/// content that lays itself out, such as a conversation.
///
/// When the profile has more than one gateway, the header names the gateway
/// the view shows (GW-022): every conversation, agent and ticket a window
/// shows belongs to it.
#[component]
pub(crate) fn View(
    icon: IconName,
    title: String,
    #[props(default)] detail: Option<Element>,
    #[props(default)] actions: Option<Element>,
    #[props(default)] fill: bool,
    children: Element,
) -> Element {
    let here = crate::elsewhere::use_label_here()();
    let detail = match (here, detail) {
        (None, detail) => detail,
        (Some(here), detail) => Some(rsx! {
            Badge { tone: BadgeTone::Accent, "Gateway {here}" }
            {detail}
        }),
    };
    rsx! { Page { title: Clipped::lines(title, 1), accent: true, fill,
        mark: rsx! { Icon { name: icon, size: IconSize::Sm } },
        detail, actions,
        {children}
    } }
}

/// The centred column of a page's sections.
#[component]
pub(crate) fn PageColumn(children: Element) -> Element {
    rsx! { PageContent { class: "a206-page", {children} } }
}

/// A page: its header, a line saying what the page is for, and its content.
#[component]
pub(crate) fn PageFrame(
    icon: IconName,
    title: String,
    description: String,
    #[props(default)] actions: Option<Element>,
    /// The place whose requests the page lists, when the route alone does
    /// not say (the work board's default project).
    #[props(default)]
    requests: Option<(a206_core::app::Place, Option<String>)>,
    children: Element,
) -> Element {
    rsx! { View { icon, title, actions,
        PageColumn {
            PageLead { "{description}" }
            if let Some((place, id)) = requests {
                crate::app_requests::RequestsAt { place, id }
            } else {
                crate::app_requests::RequestsOnPage {}
            }
            {children}
        }
    } }
}
