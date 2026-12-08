//! Forms that open in a dialog, and the titled sections of a page that list
//! what the forms add. A page shows what exists; adding to it is a step
//! taken in a dialog, not a form left open in the page.
use fc_dioxus::prelude::*;

/// A form in a dialog: its fields, then Cancel and the button that submits.
/// Built when the dialog opens and dropped when it closes, so it always
/// starts empty. Submitting closes it.
#[component]
pub(crate) fn FormDialog(
    title: String,
    #[props(default)] description: Option<String>,
    #[props(default)] size: DialogSize,
    /// What the submitting button says.
    submit: String,
    /// Whether the fields hold enough to submit.
    ready: bool,
    onsubmit: EventHandler<()>,
    onclose: EventHandler<()>,
    children: Element,
) -> Element {
    rsx! { Dialog { open: true, onclose, title: rsx! { "{title}" }, size, scrollable: true,
        description: description.map(|text| rsx! { "{text}" }),
        footer: rsx! {
            Button { variant: ButtonVariant::Ghost, onclick: move |_| onclose.call(()), "Cancel" }
            Button { variant: ButtonVariant::Primary, availability: Availability::enabled_when(ready),
                onclick: move |_| { onsubmit.call(()); onclose.call(()); },
                "{submit}"
            }
        },
        Stack { {children} }
    } }
}

/// A titled part of a page: what it lists, a line on what that is for, and
/// the actions that add to it.
#[component]
pub(crate) fn PageSection(
    title: String,
    #[props(default)] note: Option<String>,
    #[props(default)] actions: Option<Element>,
    children: Element,
) -> Element {
    let id = use_id();
    rsx! { Stack { tag: HtmlTag::Section, class: "a206-page-section", aria_labelledby: "{id}",
        header { class: "a206-page-section-head",
            div { class: "a206-page-section-lead",
                h2 { id: "{id}", class: "a206-page-section-title", "{title}" }
                if let Some(note) = note { Text { tone: TextTone::Muted, "{note}" } }
            }
            if let Some(actions) = actions { Cluster { class: "a206-page-section-actions", {actions} } }
        }
        {children}
    } }
}
