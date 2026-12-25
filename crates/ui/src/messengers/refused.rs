//! Chats and senders the gateway refused recently, with an offer to allow each.
use super::save_messenger;
use crate::State;
use a206_core::{Admission, MessengerConfig, MessengerStatus, RefusedChat};
use fc_dioxus::prelude::*;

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
            RefusedRow { key: "{refused.chat}-{refused.sender:?}", messenger: config.name.clone(), refused: refused.clone(), offer: Admission::of(&config, refused) }
        }
    }
}

#[component]
fn RefusedRow(messenger: String, refused: RefusedChat, offer: Option<Admission>) -> Element {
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
