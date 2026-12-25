//! Messengers: what is saved when one is added, and who is let in.
use super::{Driver, answering, open, words};
use crate::places::{Place, Section};
use crate::sample::Sample;
use a206_core::{Command, MessengerConfig, MessengerKind, Mode, Reply};
use a206_vault_channel::{AccessPolicy, CredentialKind, CredentialMeta};
use gpui_kit::TestAppContext;

const MESSENGERS: Place = Place::Settings(Section::Messengers);

/// The page on a gateway that takes what it is sent.
fn messengers(mut sample: Sample, cx: &mut TestAppContext) -> Driver<'_> {
    answering(&mut sample, |command| {
        let taken = matches!(
            command,
            Command::SaveSettings(_)
                | Command::SendTestMessage { .. }
                | Command::ConnectMessenger { .. }
                | Command::DisconnectMessenger { .. }
        );
        taken.then_some(Reply::Ok)
    });
    open(sample, MESSENGERS, cx)
}

impl Driver<'_> {
    /// The messengers saved since the last call, taken on as the gateway
    /// does.
    fn saved_messengers(&mut self) -> Vec<MessengerConfig> {
        match self.sent_once() {
            Command::SaveSettings(settings) => {
                self.snapshot(|snapshot| snapshot.settings = (*settings).clone());
                settings.messengers
            }
            other => panic!("{other:?}"),
        }
    }
}

#[gpui_kit::test]
fn a_messenger_is_added_with_a_key_from_the_vault(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let model = sample.snapshot.settings.default_model.clone();
    let mut driver = messengers(sample, cx);
    driver.click("Add a messenger…");
    driver.click("Key");
    driver.click("menu:Telegram bot");
    driver.click("Mode");
    driver.click("menu:Plan");
    driver.click("Add");
    let saved = driver.saved_messengers();
    let added = MessengerConfig {
        enabled: true,
        credential: Some("telegram-bot".to_owned()),
        model,
        mode: Mode::Plan,
        ..MessengerConfig::new("telegram".to_owned(), MessengerKind::Telegram)
    };
    assert_eq!(saved.last(), Some(&added));
    driver.click("Add a messenger…");
    driver.click("Key");
    driver.click("menu:Telegram bot");
    driver.click("Turn it on. Nobody is let in until you allow them.");
    driver.click("Add");
    let saved = driver.saved_messengers();
    let another = saved.last().unwrap();
    assert_eq!(another.name, "telegram-2", "a name has one messenger");
    assert!(!another.enabled);
}

#[gpui_kit::test]
fn each_service_asks_for_what_it_needs(cx: &mut TestAppContext) {
    let mut driver = messengers(Sample::new(), cx);
    driver.click("Add a messenger…");
    assert!(!driver.shows("Homeserver"));
    driver.click("Service");
    driver.click("menu:Matrix");
    driver.click("Homeserver");
    driver.paste("Matrix.example.org/_matrix");
    driver.click("Key");
    driver.click("menu:Matrix bot");
    driver.click("Add");
    let saved = driver.saved_messengers();
    let matrix = saved.last().unwrap();
    assert_eq!(matrix.name, "matrix-2");
    assert_eq!(
        matrix.endpoint.as_deref(),
        Some("https://matrix.example.org")
    );
    driver.click("Add a messenger…");
    driver.click("Service");
    driver.click("menu:Signal");
    assert!(!driver.shows("Key"), "signal-cli keeps it");
    driver.click("signal-cli daemon");
    driver.paste("/run/signal/socket");
    driver.click("Account");
    driver.paste("+15551234567");
    driver.click("Add");
    let saved = driver.saved_messengers();
    let signal = saved.last().unwrap();
    assert_eq!(
        signal.endpoint.as_deref(),
        Some("unix:///run/signal/socket")
    );
    assert_eq!(signal.login.as_deref(), Some("+15551234567"));
    driver.click("Add a messenger…");
    driver.click("Service");
    driver.click("menu:Slack");
    assert!(driver.shows("Bot token") && driver.shows("App-level token"));
}

#[gpui_kit::test]
fn an_irc_password_added_in_a_terminal_is_offered(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let vault = sample.vault.clone();
    let mut driver = messengers(sample, cx);
    driver.click("Add a messenger…");
    driver.click("Service");
    driver.click("menu:IRC");
    driver.click("Server");
    driver.paste("ircs://[2001:db8::1]");
    driver.click("Key");
    assert!(!driver.shows("menu:Add a key…"), "the vault refuses it");
    driver.click("menu:How to add a key…");
    driver.click("Copy");
    let command = driver.cx.read_from_clipboard().unwrap().text().unwrap();
    let server = "ircs://[2001:db8::1]:6697";
    // A shell could take the brackets for a pattern.
    assert!(command.ends_with(&format!(
        "vault add NAME --kind token --destination '{server}'"
    )));
    driver.press("escape");
    driver.settle();
    driver.settle();
    // The terminal is another window.
    driver.cx.deactivate_window();
    let meta = CredentialMeta {
        label: "Channel bot".to_owned(),
        kind: CredentialKind::Token,
        policy: AccessPolicy::WithApproval,
        description: None,
        disabled: false,
        destinations: vec![server.to_owned()],
    };
    vault.borrow_mut().hold("channel-bot", meta);
    driver.cx.update(|window, _| window.activate_window());
    driver.settle();
    driver.click("Nickname");
    driver.paste("channelbot");
    driver.click("Key");
    driver.click("menu:Channel bot");
    driver.click("Add");
    let saved = driver.saved_messengers();
    let irc = saved.last().unwrap();
    assert_eq!(irc.endpoint.as_deref(), Some(server));
    assert_eq!(irc.credential.as_deref(), Some("channel-bot"));
}

#[gpui_kit::test]
fn whoever_asks_is_let_in_by_a_click(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let status = &sample.snapshot.messengers[0];
    let (sender, chat) = (
        status.refused[0].sender.clone().unwrap(),
        status.refused[1].chat.clone(),
    );
    let mut driver = messengers(sample, cx);
    driver.click("messenger:team");
    driver.click("Allow chat");
    assert!(driver.saved_messengers()[0].allowed_chats.contains(&chat));
    driver.click("Allow sender");
    assert!(driver.saved_messengers()[0].allowed_users.contains(&sender));
    assert!(!driver.shows("Waiting to be let in"));
}

#[gpui_kit::test]
fn chats_are_allowed_by_their_id_tested_and_removed(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    let team = &mut sample.snapshot.settings.messengers[0];
    team.allowed_chats.clear();
    team.allowed_users.clear();
    let mut driver = messengers(sample, cx);
    driver.click("messenger:team");
    let chat = words().replace(' ', "-");
    driver.click("Id of a chat");
    driver.paste(&chat);
    driver.press("enter");
    let saved = driver.saved_messengers();
    assert_eq!(saved[0].allowed_chats, [chat.clone()].into());
    driver.click("Send a test");
    let destination = format!("team/{chat}");
    assert_eq!(driver.sent_once(), Command::SendTestMessage { destination });
    driver.click("Remove");
    assert!(driver.saved_messengers()[0].allowed_chats.is_empty());
}

#[gpui_kit::test]
fn a_messenger_is_turned_off_and_disconnected(cx: &mut TestAppContext) {
    let mut driver = messengers(Sample::new(), cx);
    driver.click("Turn on team");
    assert!(!driver.saved_messengers()[0].enabled);
    driver.click("Turn on team");
    assert!(driver.saved_messengers()[0].enabled);
    driver.click("more:team");
    driver.click("menu:Disconnect");
    let name = "team".to_owned();
    assert_eq!(driver.sent_once(), Command::DisconnectMessenger { name });
}
