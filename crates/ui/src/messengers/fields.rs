//! The one-line forms on a messenger card: its credentials, login and
//! allow-lists, each a draft input with the button that saves it.
use super::{chat_destination, edit_list, save_messenger};
use crate::{State, dispatch};
use a206_core::Command;
use fc_dioxus::prelude::*;

/// A one-line input and the button that submits it, in one control row.
/// The button waits for text, and the input clears once it is submitted.
#[component]
fn DraftField(
    label: String,
    placeholder: String,
    action: String,
    onsubmit: EventHandler<String>,
) -> Element {
    let mut draft = use_signal(String::new);
    let ready = !draft().trim().is_empty();
    rsx! {
        Field { label: rsx! { "{label}" },
          // Enter in the input presses the button (keyboard.js).
          div { class: "a206-field-controls", "data-a206-default-scope": "true",
            Input { value: ReadSignal::from(draft), oninput: move |v| draft.set(v), placeholder }
            Button { size: ButtonSize::Sm, variant: ButtonVariant::Secondary, availability: Availability::enabled_when(ready), onclick: move |_| {
                onsubmit.call(draft().trim().to_owned());
                draft.set(String::new());
            }, "{action}" }
          }
        }
    }
}

/// The vault credential an entry uses, or its app-level one when `app`, with
/// a field to choose another (an imported entry arrives with none).
#[component]
pub(super) fn CredentialRow(messenger: String, app: bool, current: Option<String>) -> Element {
    let state = use_context::<State>();
    let shown = match (&current, app) {
        (Some(credential), false) => format!("Token: vault credential {credential}"),
        (Some(credential), true) => format!("App-level token: vault credential {credential}"),
        (None, false) => "No vault credential chosen; it cannot connect.".to_owned(),
        (None, true) => "No app-level token chosen; it cannot receive messages.".to_owned(),
    };
    let label = if app {
        "App-level token credential"
    } else {
        "Vault credential"
    };
    let action = if current.is_some() {
        "Change credential"
    } else {
        "Use credential"
    };
    rsx! {
        Text { tone: TextTone::Muted, "{shown}" }
        DraftField { label, placeholder: "Credential name", action, onsubmit: move |value: String| {
            save_messenger(state, &messenger, |m| if app { m.app_credential = Some(value) } else { m.credential = Some(value) });
        } }
    }
}

/// The services account an IRC entry signs in as, with a field to change it.
#[component]
pub(super) fn LoginRow(messenger: String, current: Option<String>) -> Element {
    let state = use_context::<State>();
    let shown = match &current {
        Some(login) => format!("Signs in as {login}"),
        None => "No login chosen; it cannot connect.".to_owned(),
    };
    let action = if current.is_some() {
        "Change login"
    } else {
        "Use login"
    };
    rsx! {
        Text { tone: TextTone::Muted, "{shown}" }
        DraftField { label: "Login", placeholder: "Nickname", action, onsubmit: move |value: String| {
            save_messenger(state, &messenger, |m| m.login = Some(value));
        } }
    }
}

/// One allow-list: chats, or senders when `senders`. `testable` offers a
/// test send to each chat.
#[component]
pub(super) fn AllowList(
    messenger: String,
    title: String,
    hint: String,
    entries: Vec<String>,
    senders: bool,
    testable: bool,
) -> Element {
    let state = use_context::<State>();
    let (label, placeholder, action) = if senders {
        ("Sender id to allow", "Sender id", "Allow sender")
    } else {
        ("Chat id to allow", "Chat id", "Allow chat")
    };
    rsx! {
        h3 { "{title}" }
        Text { tone: TextTone::Muted, "{hint}" }
        if entries.is_empty() { Text { tone: TextTone::Muted, "None." } }
        for entry in entries {
            Cluster { key: "{entry}", justify: ClusterJustify::Between,
                code { "{entry}" }
                Cluster {
                    if !senders {
                        Button { size: ButtonSize::Sm, variant: ButtonVariant::Ghost, aria_label: format!("Send test message to {entry} using {messenger}"), availability: Availability::enabled_when(testable), onclick: { let destination = chat_destination(&messenger, &entry); move |_| dispatch(state, Command::SendTestMessage { destination: destination.clone() }) }, "Send test" }
                    }
                    Button { size: ButtonSize::Sm, variant: ButtonVariant::Ghost, onclick: { let messenger = messenger.clone(); let entry = entry.clone(); move |_| edit_list(state, &messenger, senders, |list, _| { list.remove(&entry); }) }, "Remove" }
                }
            }
        }
        DraftField { label, placeholder, action, onsubmit: move |value: String| {
            edit_list(state, &messenger, senders, |list, kind| { list.insert(kind.fold(&value)); });
        } }
    }
}
