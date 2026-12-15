//! Messengers: chat service accounts whose allowed chats talk to threads.
//! Every change is a `SaveSettings` the gateway validates; nothing here
//! connects an entry or allows a chat unless the user does it.
mod add;
mod card;
mod fields;
mod refused;

use crate::{
    PageFrame, State,
    catalogs::{current_models, use_catalog_clock},
    dispatch,
};
use a206_core::{
    Command, MessengerConfig, MessengerKind, MessengerState, MessengerStatus, ModelKey, Snapshot,
};
use add::AddMessenger;
use card::MessengerCard;
use fc_dioxus::prelude::*;
use uuid::Uuid;

#[component]
pub(crate) fn MessengersContent() -> Element {
    let state = use_context::<State>();
    let now = use_catalog_clock(state)();
    let snapshot = state.data.read();
    let mut adding = use_signal(|| false);
    crate::overlays::DialogBusy::use_guard(adding());
    let empty = snapshot.settings.messengers.is_empty();
    rsx! { Stack {
        crate::forms::PageSection {
            title: "Messengers",
            note: "Each allowed chat gets its own conversation, which runs with that conversation's permissions and model. Bot tokens stay in the vault.",
            actions: (!empty).then(|| rsx! { Button { size: ButtonSize::Sm, variant: ButtonVariant::Primary, aria_haspopup: "dialog", onclick: move |_| adding.set(true),
                Icon { name: IconName::Plus, size: IconSize::Sm } "Add messenger" } }),
            if empty {
                EmptyState { title: rsx! { "No messengers yet" }, icon: rsx! { Icon { name: IconName::Send } },
                    body: rsx! { "Add Telegram, Matrix, Discord, Slack, IRC, Signal, Beeper or a webhook. A new messenger stays off until you turn it on." },
                    actions: rsx! { Button { size: ButtonSize::Sm, variant: ButtonVariant::Primary, aria_haspopup: "dialog", onclick: move |_| adding.set(true),
                        Icon { name: IconName::Plus, size: IconSize::Sm } "Add messenger" } } }
            }
            for messenger in &snapshot.settings.messengers {
                MessengerCard { key: "{messenger.name}", now, config: messenger.clone(), status: snapshot.messengers.iter().find(|s| s.name == messenger.name).cloned().unwrap_or_default() }
            }
        }
        if adding() { AddMessenger { onclose: move |_| adding.set(false) } }
    } }
}

#[component]
pub(crate) fn Messengers() -> Element {
    rsx! { PageFrame { icon: IconName::Send, title: "Messengers", description: "Each allowed chat gets its own conversation, which runs with that conversation's permissions and model. Bot tokens stay in the vault.",
        MessengersContent {}
    } }
}

/// Save settings with the entry named `name` changed by `edit`.
fn save_messenger(state: State, name: &str, edit: impl FnOnce(&mut MessengerConfig)) {
    let mut settings = state.data.read().settings.clone();
    if let Some(entry) = settings.messengers.iter_mut().find(|m| m.name == name) {
        edit(entry);
        dispatch(state, Command::SaveSettings(Box::new(settings)));
    }
}

/// Edit one of an entry's allow-lists: chats, or senders when `senders`.
fn edit_list(
    state: State,
    messenger: &str,
    senders: bool,
    edit: impl FnOnce(&mut std::collections::BTreeSet<String>, MessengerKind),
) {
    save_messenger(state, messenger, |m| {
        let kind = m.kind;
        edit(
            if senders {
                &mut m.allowed_users
            } else {
                &mut m.allowed_chats
            },
            kind,
        )
    });
}

/// `provider:model` choices from the current API catalogs, grouped by connection.
fn model_choices(snapshot: &Snapshot, now: u64) -> Vec<SelectChoice> {
    current_models(snapshot, now)
        .map(|model| {
            let provider = snapshot.provider(model.key.provider).map_or_else(
                || "Unavailable connection".to_owned(),
                |p| crate::shared_providers::named(p, p.label.clone()),
            );
            SelectChoice::new(model_value(&model.key), &model.name).in_group(provider)
        })
        .collect()
}

fn model_value(key: &ModelKey) -> String {
    format!("{}:{}", key.provider, key.model)
}

fn parse_model(value: &str) -> Option<ModelKey> {
    let (provider, model) = value.split_once(':')?;
    Some(ModelKey {
        provider: Uuid::parse_str(provider).ok()?,
        model: model.to_owned(),
    })
}

/// Whether the user can send a test message to an allowed chat of `config`
/// now: the gateway offers a chat only while its messenger is connected.
fn chat_tests_available(config: &MessengerConfig, status: &MessengerStatus) -> bool {
    !config.kind.is_send_only() && config.enabled && status.state == MessengerState::Connected
}

/// Where a test message to `chat` of messenger `name` is sent.
fn chat_destination(name: &str, chat: &str) -> String {
    format!("{name}/{chat}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::RefusedChat;
    use refused::Offer;

    fn refused(chat: &str, sender: Option<&str>) -> RefusedChat {
        RefusedChat {
            chat: chat.to_owned(),
            sender: sender.map(str::to_owned),
            title: None,
            count: 1,
            last_at: 0,
        }
    }

    #[test]
    fn an_offer_admits_exactly_the_refused_message_and_then_disappears() {
        let id = || Uuid::new_v4().simple().to_string();
        let mut config = MessengerConfig::new(format!("m-{}", id()), MessengerKind::Telegram);
        let (chat, sender) = (id(), id());
        // A refused private chat: allowing the chat admits it.
        let private = refused(&chat, None);
        assert!(!config.accepts(&chat, Some(&chat), false));
        let offer = Offer::for_refused(&config, &private).unwrap();
        offer.apply(&mut config);
        assert!(config.accepts(&chat, Some(&chat), false));
        assert_eq!(Offer::for_refused(&config, &private), None);
        // A refused group sender in that chat: allowing the sender admits it.
        let member = refused(&chat, Some(&sender));
        assert!(!config.accepts(&chat, Some(&sender), true));
        let offer = Offer::for_refused(&config, &member).unwrap();
        offer.apply(&mut config);
        assert!(config.accepts(&chat, Some(&sender), true));
        assert_eq!(Offer::for_refused(&config, &member), None);
        // A sender in a chat that is not allowed is offered nothing: allowing
        // the sender alone would not admit them.
        assert_eq!(
            Offer::for_refused(&config, &refused(&id(), Some(&id()))),
            None
        );
    }

    #[test]
    fn expired_catalogs_offer_no_models() {
        let key = ModelKey {
            provider: Uuid::new_v4(),
            model: Uuid::new_v4().to_string(),
        };
        let expires_at = u64::from(Uuid::new_v4().as_fields().1) + 1;
        let mut snapshot = crate::empty_snapshot();
        snapshot.catalogs.push(a206_core::Catalog {
            provider: key.provider,
            source: Uuid::new_v4().to_string(),
            fetched_at: 0,
            expires_at,
            models: vec![a206_core::ModelInfo {
                key: key.clone(),
                name: Uuid::new_v4().to_string(),
                context_limit: None,
                output_limit: None,
                input_cost_per_token: None,
                output_cost_per_token: None,
                reasoning: None,
                reasoning_efforts: vec![],
                reasoning_object: false,
                image_input: None,
            }],
            balance: None,
            balance_currency: None,
            token_balance: None,
        });
        assert_eq!(model_choices(&snapshot, expires_at - 1).len(), 1);
        assert!(current_models(&snapshot, expires_at - 1).any(|m| m.key == key));
        assert!(model_choices(&snapshot, expires_at).is_empty());
        assert_eq!(current_models(&snapshot, expires_at).count(), 0);
    }

    #[test]
    fn chat_tests_are_offered_only_while_an_enabled_chat_messenger_is_connected() {
        let id = || Uuid::new_v4().simple().to_string();
        let (name, chat) = (format!("m-{}", id()), id());
        let mut config = MessengerConfig::new(name.clone(), MessengerKind::Telegram);
        config.enabled = true;
        let mut status = MessengerStatus {
            state: MessengerState::Connected,
            ..MessengerStatus::default()
        };
        assert!(chat_tests_available(&config, &status));
        for state in [
            MessengerState::Stopped,
            MessengerState::Connecting,
            MessengerState::Failed,
            MessengerState::WaitingForVault,
        ] {
            status.state = state;
            assert!(!chat_tests_available(&config, &status), "{state:?}");
        }
        status.state = MessengerState::Connected;
        config.enabled = false;
        assert!(!chat_tests_available(&config, &status));
        // A webhook has no chats; its card has its own test button.
        let mut webhook = MessengerConfig::new(name.clone(), MessengerKind::Webhook);
        webhook.enabled = true;
        assert!(!chat_tests_available(&webhook, &status));
        assert_eq!(chat_destination(&name, &chat), format!("{name}/{chat}"));
    }

    fn render_page(snapshot: a206_core::Snapshot) -> String {
        crate::route::tests::render_page(snapshot, || rsx! { Messengers {} })
    }

    fn assert_labeled_control(html: &str, label: &str, placeholder: &str, action: &str) {
        let label_text = format!(">{label}</label>");
        let label_end = html.find(&label_text).expect("visible field label");
        let label_start = html[..label_end]
            .rfind("<label ")
            .expect("field label element");
        let label_markup = &html[label_start..label_end + label_text.len()];
        let id = label_markup
            .split_once("for=\"")
            .and_then(|(_, rest)| rest.split_once('"').map(|(id, _)| id))
            .expect("label input id");
        // Its own group, so Enter in the input presses its button (keyboard.js).
        let controls = format!(
            "<div class=\"a206-field-controls\" data-a206-default-scope=\"true\"><input id=\"{id}\""
        );
        let controls_start = html.find(&controls).expect("input in control row");
        let controls_end = controls_start
            + html[controls_start..]
                .find("</div>")
                .expect("control row end");
        let controls = &html[controls_start..controls_end];
        assert!(controls.contains(&format!("placeholder=\"{placeholder}\"")));
        assert!(controls.contains(action));
    }

    #[test]
    fn messenger_inputs_keep_visible_labels_and_control_rows() {
        let mut snapshot = crate::empty_snapshot();
        snapshot
            .settings
            .messengers
            .push(MessengerConfig::new("irc-test".into(), MessengerKind::Irc));
        snapshot.settings.messengers.push(MessengerConfig::new(
            "slack-test".into(),
            MessengerKind::Slack,
        ));
        let html = render_page(snapshot);

        assert_labeled_control(&html, "Login", "Nickname", "Use login");
        assert_labeled_control(
            &html,
            "Vault credential",
            "Credential name",
            "Use credential",
        );
        assert_labeled_control(
            &html,
            "App-level token credential",
            "Credential name",
            "Use credential",
        );
        assert_labeled_control(&html, "Chat id to allow", "Chat id", "Allow chat");
        assert_labeled_control(&html, "Sender id to allow", "Sender id", "Allow sender");
    }

    #[test]
    fn allowed_chats_of_a_connected_messenger_offer_a_test_send() {
        let id = || Uuid::new_v4().simple().to_string();
        let mut config = MessengerConfig::new(format!("m-{}", id()), MessengerKind::Telegram);
        config.enabled = true;
        config.allowed_chats.insert(id());
        config.allowed_users.insert(id());
        let mut snapshot = crate::empty_snapshot();
        snapshot.settings.messengers.push(config.clone());
        snapshot.messengers.push(MessengerStatus {
            name: config.name.clone(),
            state: MessengerState::Connected,
            ..MessengerStatus::default()
        });
        // The one test button's tag: offered for the chat, not the sender.
        let button = |html: &str| {
            assert_eq!(html.matches(">Send test<").count(), 1, "{html}");
            let end = html.find(">Send test<").unwrap();
            let start = html[..end].rfind("<button").unwrap();
            html[start..end].to_owned()
        };
        let connected = button(&render_page(snapshot.clone()));
        assert!(!connected.contains("disabled"), "{connected}");
        snapshot.messengers[0].state = MessengerState::Stopped;
        let stopped = button(&render_page(snapshot));
        assert!(stopped.contains("disabled"), "{stopped}");
    }

    #[test]
    fn chat_test_buttons_name_each_destination_and_messenger() {
        let id = || Uuid::new_v4().simple().to_string();
        let mut config = MessengerConfig::new(format!("m-{}", id()), MessengerKind::Telegram);
        config.enabled = true;
        let chats = [id(), id()];
        config.allowed_chats.extend(chats.iter().cloned());
        let mut snapshot = crate::empty_snapshot();
        snapshot.settings.messengers.push(config.clone());
        snapshot.messengers.push(MessengerStatus {
            name: config.name.clone(),
            state: MessengerState::Connected,
            ..MessengerStatus::default()
        });
        let html = render_page(snapshot.clone());
        assert_eq!(html.matches(">Send test<").count(), 2);
        for chat in &chats {
            let label = format!(
                "aria-label=\"Send test message to {chat} using {}\"",
                config.name
            );
            assert_eq!(html.matches(&label).count(), 1, "{html}");
        }
        // Disabled buttons keep the same destination names.
        snapshot.messengers[0].state = MessengerState::Stopped;
        let html = render_page(snapshot);
        for chat in &chats {
            assert!(
                html.contains(&format!(
                    "aria-label=\"Send test message to {chat} using {}\"",
                    config.name
                )),
                "{html}"
            );
        }
    }

    #[test]
    fn model_values_round_trip_even_when_ids_contain_colons() {
        let key = ModelKey {
            provider: Uuid::new_v4(),
            model: format!("{}:{}", Uuid::new_v4(), Uuid::new_v4()),
        };
        assert_eq!(parse_model(&model_value(&key)), Some(key));
        assert_eq!(parse_model(&Uuid::new_v4().to_string()), None);
    }

    #[test]
    fn messengers_content_renders_without_h1_and_keeps_list_and_add_button() {
        let mut snapshot = crate::empty_snapshot();
        snapshot
            .settings
            .messengers
            .push(MessengerConfig::new("irc-test".into(), MessengerKind::Irc));
        let html = crate::route::tests::render_page(snapshot, || rsx! { MessengersContent {} });
        assert!(
            !html.contains("<h1"),
            "modal content must not render h1: {html}"
        );
        assert!(html.contains("irc-test"), "missing messenger card: {html}");
        assert!(
            html.contains("Add messenger"),
            "missing Add messenger button: {html}"
        );
    }
}
