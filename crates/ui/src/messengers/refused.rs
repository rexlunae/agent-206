//! Chats and senders the gateway refused recently, with an offer to allow each.
use super::save_messenger;
use crate::State;
use a206_core::{MessengerConfig, MessengerStatus, RefusedChat};
use fc_dioxus::prelude::*;

/// What allowing a refused message would add: its chat, or its sender in an
/// already allowed chat. `None` when allowing it needs nothing more.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Offer {
    Chat(String),
    Sender(String),
}

impl Offer {
    pub(super) fn for_refused(config: &MessengerConfig, refused: &RefusedChat) -> Option<Self> {
        let chat_allowed = config.allowed_chats.contains(&refused.chat);
        match &refused.sender {
            Some(sender) => (chat_allowed && !config.allowed_users.contains(sender))
                .then(|| Self::Sender(sender.clone())),
            None => (!chat_allowed).then(|| Self::Chat(refused.chat.clone())),
        }
    }
    pub(super) fn apply(&self, config: &mut MessengerConfig) {
        match self {
            Self::Chat(chat) => config.allowed_chats.insert(chat.clone()),
            Self::Sender(sender) => config.allowed_users.insert(sender.clone()),
        };
    }
    fn label(&self) -> &'static str {
        match self {
            Self::Chat(_) => "Allow chat",
            Self::Sender(_) => "Allow sender",
        }
    }
}

/// The refused list of one messenger, newest first; nothing when empty.
#[component]
pub(super) fn RefusedList(config: MessengerConfig, status: MessengerStatus) -> Element {
    if status.refused.is_empty() {
        return rsx! {};
    }
    rsx! {
        h3 { "Refused recently" }
        Text { tone: TextTone::Muted, "The latest {a206_core::messengers::MAX_REFUSED_CHATS} refused chats or senders are shown. Older entries are replaced; add other room IDs under Allowed chats. Titles come from the chat service and may be misleading. Allow only chats and people you recognize." }
        for refused in status.refused.iter().rev() {
            RefusedRow { key: "{refused.chat}-{refused.sender:?}", messenger: config.name.clone(), refused: refused.clone(), offer: Offer::for_refused(&config, refused) }
        }
    }
}

#[component]
fn RefusedRow(messenger: String, refused: RefusedChat, offer: Option<Offer>) -> Element {
    let state = use_context::<State>();
    let who = match (&refused.sender, &refused.title) {
        (Some(sender), Some(title)) => {
            format!("Sender {sender} in chat {} ({title})", refused.chat)
        }
        (Some(sender), None) => format!("Sender {sender} in chat {}", refused.chat),
        (None, Some(title)) => format!("Chat {} ({title})", refused.chat),
        (None, None) => format!("Chat {}", refused.chat),
    };
    let times = if refused.count == 1 {
        "once".to_owned()
    } else {
        format!("{} times", refused.count)
    };
    rsx! { Cluster { justify: ClusterJustify::Between,
        span { "{who} · refused {times}" }
        if let Some(offer) = offer {
            Button { size: ButtonSize::Sm, variant: ButtonVariant::Secondary, onclick: { let offer = offer.clone(); move |_| save_messenger(state, &messenger, |m| offer.apply(m)) }, "{offer.label()}" }
        }
    } }
}
