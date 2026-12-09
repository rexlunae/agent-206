//! Forms that open in a dialog, and the titled sections of a page that list
//! what the forms add. A page shows what exists; adding to it is a step
//! taken in a dialog, not a form left open in the page.
use crate::{Saving, error::ErrorNotice};
use fc_dioxus::prelude::*;

/// A form in a dialog: its fields, then Cancel and the button that submits.
/// Built when the dialog opens and dropped when it closes, so it always
/// starts empty. It closes once the gateway has taken what it sent; a save
/// the gateway refuses is shown above the fields, which keep what was typed.
#[component]
pub(crate) fn FormDialog(
    title: String,
    #[props(default)] description: Option<String>,
    #[props(default)] size: DialogSize,
    /// What the submitting button says.
    submit: String,
    /// Whether the fields hold enough to submit.
    ready: bool,
    /// Send the form's command with [`State::save_settings_for`] and this
    /// handle, so the answer comes back here.
    onsubmit: EventHandler<Saving>,
    onclose: EventHandler<()>,
    children: Element,
) -> Element {
    let saving = Saving::use_new();
    use_effect(move || {
        if saving.saved() {
            onclose.call(());
        }
    });
    let sending = saving.sending();
    rsx! { Dialog { open: true, onclose: move |()| if !saving.sending() { onclose.call(()); }, title: rsx! { "{title}" }, size, scrollable: true,
        description: description.map(|text| rsx! { "{text}" }),
        footer: rsx! {
            Button { variant: ButtonVariant::Ghost, availability: Availability::enabled_when(!sending), onclick: move |_| if !saving.sending() { onclose.call(()); }, "Cancel" }
            Button { variant: ButtonVariant::Primary, availability: Availability::enabled_when(ready && !sending),
                onclick: move |_| onsubmit.call(saving),
                if sending { "Saving…" } else { "{submit}" }
            }
        },
        Stack {
            if let Some(report) = saving.rejected() {
                ErrorNotice { report, title: "Not saved".to_string(), dismiss: move |()| saving.dismiss() }
            }
            {children}
        }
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
    rsx! { Card { as_: CardTag::Section, aria_labelledby: "{id}",
        CardHeader { class: "a206-section-header",
            CardHeading {
                CardTitle { level: HeadingLevel::H2, id: "{id}", "{title}" }
                if let Some(note) = note { CardSubtitle { "{note}" } }
            }
            if let Some(actions) = actions { Cluster { {actions} } }
        }
        CardBody { Stack { {children} } }
    } }
}
