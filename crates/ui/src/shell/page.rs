//! The frame every workspace page sits in: its heading and, for settings
//! pages, the way back to all settings.
use crate::route::Route;
use fc_dioxus::prelude::*;

#[component]
pub(crate) fn PageFrame(
    icon: IconName,
    kicker: String,
    title: String,
    description: String,
    #[props(default)] settings_child: bool,
    children: Element,
) -> Element {
    rsx! { section { class: "a206-page", div { class: "a206-page-inner",
        if settings_child {
            nav { aria_label: "Settings navigation",
                LinkButton { size: ButtonSize::Sm, variant: ButtonVariant::Ghost, href: Route::Settings {}.to_string(),
                    Icon { name: IconName::ArrowStart, size: IconSize::Sm } "All settings"
                }
            }
        }
        header {
            Text { overline: true, tone: TextTone::Muted, "{kicker}" }
            div { class: "a206-page-heading", PageIcon { name: icon } h1 { "{title}" } }
            Text { tone: TextTone::Muted, "{description}" }
        }
        {children}
    } } }
}

#[component]
pub(crate) fn PageIcon(name: IconName) -> Element {
    rsx! { span { class: "a206-page-icon", Icon { name, size: IconSize::Lg } } }
}
