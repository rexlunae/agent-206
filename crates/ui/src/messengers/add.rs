//! The form that adds a messenger entry. A new entry stays off and allows
//! no chat until the user says so.
use crate::State;
use a206_core::{MessengerConfig, MessengerKind, WebhookFormat};
use fc_dioxus::prelude::*;

/// How the form asks for the entry's server, which differs by service.
struct Endpoint {
    label: &'static str,
    hint: &'static str,
    placeholder: &'static str,
}

impl Endpoint {
    fn of(kind: Option<MessengerKind>) -> Self {
        let irc = kind.is_some_and(MessengerKind::is_irc);
        let signal = kind.is_some_and(MessengerKind::is_signal);
        let webhook = kind.is_some_and(MessengerKind::is_send_only);
        // A federated service has no official server to fall back on.
        let needs_endpoint = kind.is_some_and(|k| k.default_endpoint().is_none());
        let label = if irc {
            "Server"
        } else if signal {
            "signal-cli daemon"
        } else {
            "API endpoint"
        };
        let hint = if irc {
            "Required: the IRC server, as ircs://host or ircs://host:port. Only TLS is used."
        } else if signal {
            "Required: your signal-cli daemon's socket, as unix:///path/to/socket or tcp://127.0.0.1:port. Agent 206 never starts or stops it."
        } else if webhook {
            "Required: the webhook URL's origin, such as https://hooks.slack.com, with no path. The vault credential holds the whole URL."
        } else if needs_endpoint {
            "Required: your homeserver's client API origin, with no path."
        } else if kind == Some(MessengerKind::Beeper) {
            "Leave empty for Beeper Desktop on the gateway's computer. Beeper elsewhere needs an https:// origin."
        } else {
            "Leave empty for the service's official API. An origin only, with no path."
        };
        let placeholder = kind
            .and_then(MessengerKind::default_endpoint)
            .unwrap_or(if irc {
                "ircs://irc.example"
            } else if signal {
                "unix:///run/user/1000/signal-cli/socket"
            } else if webhook {
                "https://hooks.slack.com"
            } else {
                "https://homeserver.example"
            });
        Self {
            label,
            hint,
            placeholder,
        }
    }
}

#[component]
pub(super) fn AddMessenger() -> Element {
    let state = use_context::<State>();
    let mut name = use_signal(String::new);
    let mut kind = use_signal(|| Some(MessengerKind::Telegram.label().to_owned()));
    let mut credential = use_signal(String::new);
    let mut app_credential = use_signal(String::new);
    let mut server = use_signal(String::new);
    let mut login = use_signal(String::new);
    let mut format = use_signal(|| Some(WebhookFormat::Text.label().to_owned()));
    let selected = MessengerKind::ALL
        .into_iter()
        .find(|k| Some(k.label()) == kind().as_deref());
    // A federated service has no official server to fall back on.
    let needs_endpoint = selected.is_some_and(|k| k.default_endpoint().is_none());
    let needs_app = selected.is_some_and(MessengerKind::needs_app_credential);
    let needs_login = selected.is_some_and(MessengerKind::needs_login);
    let needs_credential = selected.is_some_and(MessengerKind::needs_credential);
    let signal = selected.is_some_and(MessengerKind::is_signal);
    let webhook = selected.is_some_and(MessengerKind::is_send_only);
    let chosen_format = WebhookFormat::ALL
        .into_iter()
        .find(|f| Some(f.label()) == format().as_deref())
        .unwrap_or_default();
    let ready = selected.is_some()
        && (!needs_login || !login().trim().is_empty())
        && !name().trim().is_empty()
        && (!needs_credential || !credential().trim().is_empty())
        && (!needs_app || !app_credential().trim().is_empty())
        && (!needs_endpoint || !server().trim().is_empty());
    let endpoint = Endpoint::of(selected);
    rsx! { Card { variant: CardVariant::Elevated,
        CardHeader { CardTitle { "Add a messenger" } CardSubtitle { "It stays off and allows no chat until you say so." } }
        CardBody {
            if let Some(kind) = selected { Text { tone: TextTone::Muted, "{kind.credential_help()}." } }
            GridAuto {
                Field { label: rsx! { "Name" }, hint: rsx! { "Lowercase letters, digits and hyphens." }, Input { value: ReadSignal::from(name), oninput: move |v| name.set(v), placeholder: "team" } }
                Field { label: rsx! { "Service" }, Select { label: name!("Chat service"), value: ReadSignal::from(kind),
                    options: MessengerKind::ALL.into_iter().map(|k| SelectChoice::new(k.label(), k.label())).collect(),
                    onchange: move |value: String| kind.set(Some(value))
                } }
                if webhook {
                    Field { label: rsx! { "Message format" }, Select { label: name!("Message format"), value: ReadSignal::from(format),
                        options: WebhookFormat::ALL.into_iter().map(|f| SelectChoice::new(f.label(), f.label())).collect(),
                        onchange: move |value: String| format.set(Some(value))
                    } }
                }
                if needs_credential {
                    Field { label: rsx! { "Vault credential" }, hint: rsx! { if webhook { "The name of the vault entry holding the webhook URL, never the URL itself." } else { "The name of the vault entry holding the token, never the token itself." } }, Input { value: ReadSignal::from(credential), oninput: move |v| credential.set(v), placeholder: "Credential name" } }
                }
                if needs_login {
                    Field { label: rsx! { "Login" }, hint: rsx! { if signal { "The account's phone number (+ and digits), as signal-cli serves it." } else { "The bot's nickname, registered as an account with the network's services." } }, Input { value: ReadSignal::from(login), oninput: move |v| login.set(v), placeholder: if signal { "+15551234567" } else { "Nickname" } } }
                }
                if needs_app {
                    Field { label: rsx! { "App-level token credential" }, hint: rsx! { "The vault entry holding the app-level token the service sends events with." }, Input { value: ReadSignal::from(app_credential), oninput: move |v| app_credential.set(v), placeholder: "Credential name" } }
                }
                Field { label: rsx! { "{endpoint.label}" }, hint: rsx! { "{endpoint.hint}" }, Input { value: ReadSignal::from(server), oninput: move |v| server.set(v), placeholder: endpoint.placeholder } }
            }
        }
        CardFooter { Button { variant: ButtonVariant::Primary, availability: if ready { Availability::Enabled } else { Availability::Disabled }, onclick: move |_| {
            let Some(service) = selected else { return };
            let mut entry = MessengerConfig::new(name().trim().to_owned(), service);
            entry.credential = Some(credential().trim().to_owned()).filter(|c| service.needs_credential() && !c.is_empty());
            entry.app_credential = Some(app_credential().trim().to_owned()).filter(|c| service.needs_app_credential() && !c.is_empty());
            entry.endpoint = Some(server().trim().to_owned()).filter(|e| !e.is_empty());
            entry.login = Some(login().trim().to_owned()).filter(|l| service.needs_login() && !l.is_empty());
            entry.format = chosen_format;
            state.save_settings(|settings| settings.messengers.push(entry));
        }, "Add messenger" } }
    } }
}
