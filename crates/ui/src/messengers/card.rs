//! One configured messenger: its status, credentials, defaults for new
//! chats, allow-lists and the actions that connect or test it.
use super::{
    chat_tests_available,
    fields::{AllowList, CredentialRow, LoginRow},
    model_choices, model_value, parse_model,
    refused::RefusedList,
    save_messenger,
};
use crate::{State, catalogs::current_models, dispatch, error::ErrorNotice};
use a206_core::{
    Command, MessengerConfig, MessengerState, MessengerStatus, Mode, ModelKey, WebhookFormat,
};
use fc_dioxus::prelude::*;

fn tone(state: MessengerState) -> BadgeTone {
    match state {
        MessengerState::Connected | MessengerState::Ready => BadgeTone::Success,
        MessengerState::Connecting | MessengerState::WaitingForVault => BadgeTone::Info,
        MessengerState::Failed => BadgeTone::Danger,
        MessengerState::Stopped => BadgeTone::Neutral,
    }
}

/// `now` is the page clock, so choices and the warning agree on freshness.
#[component]
pub(super) fn MessengerCard(now: u64, config: MessengerConfig, status: MessengerStatus) -> Element {
    let state = use_context::<State>();
    let enabled = config.enabled;
    let enabled = use_memo(use_reactive!(|enabled| if enabled {
        CheckState::On
    } else {
        CheckState::Off
    }));
    let endpoint = config.endpoint().unwrap_or("no server chosen").to_owned();
    let send_only = config.kind.is_send_only();
    let name = config.name.clone();
    rsx! { Card {
        CardHeader { CardTitle { "{config.name}" } CardSubtitle { "{config.kind.label()} · {endpoint}" } }
        CardBody {
            Cluster {
                Badge { tone: tone(status.state), "{status.state.label()}" }
                if let Some(account) = &status.account { Text { tag: HtmlTag::Span, tone: TextTone::Muted, "Bot account {account}" } }
            }
            if config.kind.needs_login() {
                LoginRow { messenger: config.name.clone(), current: config.login.clone() }
            }
            if config.kind.needs_credential() {
                CredentialRow { messenger: config.name.clone(), app: false, current: config.credential.clone() }
            }
            if config.kind.needs_app_credential() {
                CredentialRow { messenger: config.name.clone(), app: true, current: config.app_credential.clone() }
            }
            Checkbox { label: rsx! { "Enabled" }, checked: ReadSignal::from(enabled), onchange: move |on: bool| save_messenger(state, &name, |m| m.enabled = on) }
            if let Some(report) = status.failure.clone() { ErrorNotice { report, title: if send_only { "Last message failed".to_string() } else { "Messenger failed".to_string() } } }
            if send_only {
                WebhookSettings { name: config.name.clone(), format: config.format }
            } else {
                ChatSettings { now, config: config.clone(), status: status.clone() }
            }
        }
        CardFooter { CardActions { config, status } }
    } }
}

/// What a send-only webhook entry posts, and how.
#[component]
fn WebhookSettings(name: String, format: WebhookFormat) -> Element {
    let state = use_context::<State>();
    let selected = use_memo(use_reactive!(|format| Some(format.label().to_owned())));
    rsx! {
        Text { tone: TextTone::Muted, "Models post here with send_message once you permit that tool in a conversation, and you approve each message. Nothing is received. Send test message posts \"{a206_core::messengers::TEST_MESSAGE}\" so you can check where messages arrive." }
        Field { label: rsx! { "Message format" },
            Select { label: name!("Message format"), value: ReadSignal::from(selected),
                options: WebhookFormat::ALL.into_iter().map(|f| SelectChoice::new(f.label(), f.label())).collect(),
                onchange: move |value: String| { if let Some(format) = WebhookFormat::ALL.into_iter().find(|f| f.label() == value) { save_messenger(state, &name, |m| m.format = format) } }
            }
        }
    }
}

/// A chat entry's defaults for new chats, its allow-lists, and what it
/// refused recently.
#[component]
fn ChatSettings(now: u64, config: MessengerConfig, status: MessengerStatus) -> Element {
    let state = use_context::<State>();
    let model_known = {
        let snapshot = state.data.read();
        config
            .model
            .as_ref()
            .is_none_or(|key| current_models(&snapshot, now).any(|m| &m.key == key))
    };
    rsx! {
        GridAuto {
            ChatModel { now, name: config.name.clone(), model: config.model.clone() }
            ChatMode { name: config.name.clone(), mode: config.mode }
        }
        if !model_known { Alert { tone: AlertTone::Warning, title: rsx! { "Model not in a current catalog" }, "The chosen model is not listed by its provider, or that list has expired. New chats cannot start until you refresh the provider on the Connections page or choose another model." } }
        AllowList { messenger: config.name.clone(), title: "Allowed chats", hint: format!("Chat ids whose messages reach a conversation. While the messenger is connected, Send test posts \"{}\" to that chat.", a206_core::messengers::TEST_MESSAGE), entries: config.allowed_chats.iter().cloned().collect::<Vec<_>>(), senders: false, testable: chat_tests_available(&config, &status) }
        AllowList { messenger: config.name.clone(), title: "Allowed senders", hint: "User ids accepted in allowed chats. Group chats accept only these senders; once any is listed, private chats do too.", entries: config.allowed_users.iter().cloned().collect::<Vec<_>>(), senders: true, testable: false }
        RefusedList { config, status }
    }
}

/// The only model a new chat's conversation may use.
#[component]
fn ChatModel(now: u64, name: String, model: Option<ModelKey>) -> Element {
    let state = use_context::<State>();
    let selected = use_memo(use_reactive!(|model| model.as_ref().map(model_value)));
    let models = model_choices(&state.data.read(), now);
    rsx! {
        Field { label: rsx! { "Model for new chats" }, hint: rsx! { "The only model a chat's conversation may use. Without one, chats are told no model is chosen." },
            if models.is_empty() {
                Text { tone: TextTone::Muted, "Connect or refresh a provider to discover models." }
            } else {
                Select { label: name!("Model for new chats"), value: ReadSignal::from(selected), options: models, placeholder: "Choose model",
                    onchange: move |value: String| { let model = parse_model(&value); save_messenger(state, &name, |m| m.model = model) }
                }
            }
        }
    }
}

/// The mode a new chat's conversation runs in.
#[component]
fn ChatMode(name: String, mode: Mode) -> Element {
    let state = use_context::<State>();
    let selected = use_memo(use_reactive!(|mode| Some(mode.label().to_owned())));
    rsx! {
        Field { label: rsx! { "Mode for new chats" },
            Select { label: name!("Mode for new chats"), value: ReadSignal::from(selected),
                options: Mode::ALL.into_iter().map(|m| SelectChoice::new(m.label(), m.label())).collect(),
                onchange: move |value: String| { if let Some(mode) = Mode::ALL.into_iter().find(|m| m.label() == value) { save_messenger(state, &name, |m| m.mode = mode) } }
            }
        }
    }
}

/// Test, connect or disconnect the entry, and remove it.
#[component]
fn CardActions(config: MessengerConfig, status: MessengerStatus) -> Element {
    let state = use_context::<State>();
    let name = config.name.clone();
    let running = matches!(
        status.state,
        MessengerState::Connected | MessengerState::Connecting | MessengerState::WaitingForVault
    );
    rsx! {
        if config.kind.is_send_only() {
            Button { variant: ButtonVariant::Secondary, availability: if config.enabled && status.state == MessengerState::Ready && config.credential.is_some() { Availability::Enabled } else { Availability::Disabled }, onclick: { let name = name.clone(); move |_| dispatch(state, Command::SendTestMessage { destination: name.clone() }) }, "Send test message" }
        } else if running {
            Button { variant: ButtonVariant::Secondary, onclick: { let name = name.clone(); move |_| dispatch(state, Command::DisconnectMessenger { name: name.clone() }) }, "Disconnect" }
        } else {
            Button { variant: ButtonVariant::Secondary, availability: if config.enabled { Availability::Enabled } else { Availability::Disabled }, onclick: { let name = name.clone(); move |_| dispatch(state, Command::ConnectMessenger { name: name.clone() }) }, "Connect" }
        }
        Button { variant: ButtonVariant::Ghost, onclick: move |_| { state.save_settings(|settings| { settings.messengers.retain(|m| m.name != name); }); }, "Remove messenger" }
    }
}
