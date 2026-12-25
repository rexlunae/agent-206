//! Messengers: a chat service with someone waiting to be let in, one that
//! cannot connect, and a webhook.
use super::{MINUTE, digits};
use a206_core::{
    ChatBinding, ErrorKind, ErrorReport, MessengerConfig, MessengerKind, MessengerState,
    MessengerStatus, ModelKey, RefusedChat, Thread,
};

/// Them, and how each stands. `talks` is the conversation of a chat.
pub fn all(
    model: &ModelKey,
    talks: &mut Thread,
    now: u64,
) -> (Vec<MessengerConfig>, Vec<MessengerStatus>) {
    let new = |name: &str, kind| MessengerConfig {
        enabled: true,
        model: Some(model.clone()),
        ..MessengerConfig::new(name.to_owned(), kind)
    };
    let (chat, group, person) = (digits(), format!("-{}", digits()), digits());
    talks.chat = Some(Box::new(ChatBinding {
        messenger: "team".to_owned(),
        chat: chat.clone(),
    }));
    let configs = vec![
        MessengerConfig {
            credential: Some("telegram-bot".to_owned()),
            allowed_chats: [chat, group.clone()].into(),
            allowed_users: [person].into(),
            ..new("team", MessengerKind::Telegram)
        },
        MessengerConfig {
            credential: Some("matrix-bot".to_owned()),
            endpoint: Some("https://matrix.example.org".to_owned()),
            ..new("matrix", MessengerKind::Matrix)
        },
        MessengerConfig {
            credential: Some("release-hook".to_owned()),
            endpoint: Some("https://hooks.example.com".to_owned()),
            model: None,
            ..new("releases", MessengerKind::Webhook)
        },
    ];
    let refused = |chat: &str, sender: Option<String>, title: Option<&str>| RefusedChat {
        chat: chat.to_owned(),
        sender,
        title: title.map(str::to_owned),
        count: 3,
        last_at: now - 4 * MINUTE,
    };
    let status = |name: &str, state| MessengerStatus {
        name: name.to_owned(),
        state,
        ..MessengerStatus::default()
    };
    let statuses = vec![
        MessengerStatus {
            account: Some("@agent206_bot".to_owned()),
            refused: vec![
                refused(&group, Some(digits()), None),
                refused(&digits(), None, Some("Release crew")),
            ],
            ..status("team", MessengerState::Connected)
        },
        MessengerStatus {
            failure: Some(ErrorReport::new(
                ErrorKind::PermissionDenied,
                "the homeserver refused the access token",
            )),
            ..status("matrix", MessengerState::Failed)
        },
        status("releases", MessengerState::Ready),
    ];
    (configs, statuses)
}
