//! The form that adds or edits a messenger.
use crate::forms::{self, Form, Saving};
use crate::models::field::ModelField;
use crate::pages::Shell;
use crate::ui;
use crate::vault::pick::{self, KeyPick};
use a206_core::messengers::{SignalDaemon, valid_irc_nick, valid_name, valid_signal_account};
use a206_core::{MessengerConfig, MessengerKind, Mode, Settings, WebhookFormat};
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::{App, ClickEvent, Context, Entity, SharedString, Window, div};

pub fn open(shell: &Shell, edits: Option<&MessengerConfig>, window: &mut Window, cx: &mut App) {
    let edits = edits.cloned();
    let title = match &edits {
        Some(edits) => format!("Edit {}", edits.name),
        None => "Add a messenger".to_owned(),
    };
    let form = cx.new(|cx| MessengerForm::new(shell, edits, window, cx));
    forms::open(title, 560., form, window, cx);
}

/// What the user does at the service first.
fn setup(kind: MessengerKind) -> &'static str {
    match kind {
        MessengerKind::Telegram => "Make a bot with @BotFather. Its token is the key.",
        MessengerKind::Matrix => {
            "Sign the bot’s account in to its homeserver. Its access token is the key."
        }
        MessengerKind::Discord => {
            "Make a bot in the Discord developer portal, and turn on its Message Content intent. Its token is the key."
        }
        MessengerKind::Slack => {
            "Make a Slack app with Socket Mode and the message events. It has a bot token (xoxb-) and an app-level token (xapp-) with connections:write."
        }
        MessengerKind::Irc => {
            "Register the bot’s nickname with the network’s services. Its password is the key."
        }
        MessengerKind::Signal => {
            "Link the account with signal-cli, and keep its daemon running: signal-cli daemon --socket PATH --receive-mode=manual"
        }
        MessengerKind::Beeper => {
            "In Beeper Desktop, turn on the Desktop API and approve a connection, under Settings, Integrations. Its token is the key. Replies are sent as you."
        }
        MessengerKind::Webhook => {
            "Make an incoming webhook in the chat service. Its whole address is the key."
        }
    }
}

/// How the form asks for the server of a service.
struct Server {
    label: &'static str,
    hint: Option<&'static str>,
    example: &'static str,
}

fn server(kind: MessengerKind) -> Server {
    let (label, hint, example) = match kind {
        MessengerKind::Matrix => ("Homeserver", None, "https://matrix.example.org"),
        MessengerKind::Irc => ("Server", None, "ircs://irc.example.org"),
        MessengerKind::Signal => (
            "signal-cli daemon",
            Some("Its socket, or tcp://127.0.0.1 and a port."),
            "/run/user/1000/signal-cli/socket",
        ),
        MessengerKind::Webhook => (
            "Service",
            Some("The start of the webhook’s address, up to the first single slash."),
            "https://hooks.slack.com",
        ),
        MessengerKind::Beeper => (
            "Server",
            Some("Only when Beeper Desktop runs on another computer."),
            "http://localhost:23373",
        ),
        MessengerKind::Telegram => (
            "Server",
            Some("Only for a Bot API server of your own."),
            "https://api.telegram.org",
        ),
        MessengerKind::Discord | MessengerKind::Slack => (
            "Server",
            Some("Only when the service’s own is reached another way."),
            kind.default_endpoint().unwrap_or_default(),
        ),
    };
    Server {
        label,
        hint,
        example,
    }
}

/// How the form asks for the account a service signs in to by name.
fn login(kind: MessengerKind) -> Option<(&'static str, &'static str)> {
    match kind {
        MessengerKind::Irc => Some(("Nickname", "The one that is registered.")),
        MessengerKind::Signal => Some((
            "Account",
            "Its phone number, + and digits, as signal-cli serves it.",
        )),
        _ => None,
    }
}

struct MessengerForm {
    shell: Shell,
    edits: Option<MessengerConfig>,
    kind: MessengerKind,
    name: Entity<InputState>,
    /// The name made from the service, which follows it until the user
    /// writes another.
    suggested: String,
    server: Entity<InputState>,
    /// Whether a server other than the service's own is asked for.
    elsewhere: bool,
    login: Entity<InputState>,
    key: KeyPick,
    app_key: KeyPick,
    format: WebhookFormat,
    model: ModelField,
    mode: Mode,
    /// Whether a new one is turned on at once.
    on: bool,
    saving: Saving,
}

/// What a messenger of `kind` is called at first.
fn usual_name(kind: MessengerKind, settings: &Settings) -> String {
    forms::free_name(&kind.label().to_lowercase(), |name| {
        settings.messengers.iter().any(|known| known.name == name)
    })
}

impl MessengerForm {
    fn new(
        shell: &Shell,
        edits: Option<MessengerConfig>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let from = edits.clone().unwrap_or_else(|| {
            let kind = MessengerKind::ALL[0];
            let settings = shell.gateway.read(cx).settings();
            let mut new = MessengerConfig::new(usual_name(kind, settings), kind);
            new.model = settings.default_model.clone();
            new
        });
        let vault = &shell.vault;
        Self {
            suggested: from.name.clone(),
            elsewhere: from.endpoint.is_some(),
            name: forms::line(from.name, "team", window, cx),
            server: forms::line(from.endpoint.unwrap_or_default(), "", window, cx),
            login: forms::line(from.login.unwrap_or_default(), "", window, cx),
            key: KeyPick::new(vault, from.credential, window, cx),
            app_key: KeyPick::new(vault, from.app_credential, window, cx),
            model: ModelField::new(
                &shell.gateway,
                from.model,
                Some("None yet"),
                |form: &mut Self| &mut form.model,
                window,
                cx,
            ),
            kind: from.kind,
            format: from.format,
            mode: from.mode,
            on: true,
            shell: shell.clone(),
            edits,
            saving: Saving::default(),
        }
    }

    fn choose(&mut self, kind: MessengerKind, window: &mut Window, cx: &mut Context<Self>) {
        if kind == self.kind {
            return;
        }
        self.kind = kind;
        self.elsewhere = false;
        if forms::written(&self.name, cx) == self.suggested {
            let settings = self.shell.gateway.read(cx).settings();
            self.suggested = usual_name(kind, settings);
            let name = self.suggested.clone();
            self.name
                .update(cx, |field, cx| field.set_value(name, window, cx));
        }
        for field in [&self.server, &self.login] {
            field.update(cx, |field, cx| field.set_value("", window, cx));
        }
        self.key.clear(window, cx);
        self.app_key.clear(window, cx);
        cx.notify();
    }

    /// The server as settings name it, when what is written can be one;
    /// the service's own when nothing is.
    fn endpoint(&self, cx: &App) -> Option<String> {
        let written = forms::written(&self.server, cx);
        if written.is_empty() {
            return self.kind.default_endpoint().map(str::to_owned);
        }
        if self.kind.is_signal() {
            let named = if written.starts_with('/') {
                format!("unix://{written}")
            } else {
                written
            };
            return SignalDaemon::parse(&named).is_ok().then_some(named);
        }
        let scheme = if self.kind.is_irc() { "ircs" } else { "https" };
        let named = match written.split_once("://") {
            Some(_) => written,
            None => format!("{scheme}://{written}"),
        };
        let origin = pick::origin(&named)?;
        let irc = origin.starts_with("irc");
        (irc == self.kind.is_irc()).then_some(origin)
    }

    fn login_fits(&self, cx: &App) -> bool {
        let login = forms::written(&self.login, cx);
        match self.kind {
            MessengerKind::Irc => valid_irc_nick(&login),
            MessengerKind::Signal => valid_signal_account(&login),
            _ => true,
        }
    }

    fn written(&self, cx: &App) -> MessengerConfig {
        let kind = self.kind;
        let endpoint = self.endpoint(cx);
        let own = kind.default_endpoint();
        let new = || MessengerConfig {
            enabled: self.on,
            ..MessengerConfig::new(forms::written(&self.name, cx), kind)
        };
        let talks = !kind.is_send_only();
        MessengerConfig {
            endpoint: endpoint.filter(|endpoint| own != Some(endpoint)),
            login: login(kind).map(|_| forms::written(&self.login, cx)),
            credential: self.key.name(cx).filter(|_| kind.needs_credential()),
            app_credential: self
                .app_key
                .name(cx)
                .filter(|_| kind.needs_app_credential()),
            format: self.format,
            model: self.model.model.clone().filter(|_| talks),
            mode: self.mode,
            ..self.edits.clone().unwrap_or_else(new)
        }
    }
}

impl Form for MessengerForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        let kind = self.kind;
        let login = login(kind).map_or("an account", |(label, _)| match label {
            "Nickname" => "a nickname",
            _ => "a phone number",
        });
        let named = self.edits.is_some() || valid_name(&forms::written(&self.name, cx));
        forms::lacking([
            (named, "a name in lowercase letters, digits and hyphens"),
            (self.endpoint(cx).is_some(), "a server"),
            (self.login_fits(cx), login),
            (
                !kind.needs_credential() || self.key.name(cx).is_some(),
                "a key",
            ),
            (
                !kind.needs_app_credential() || self.app_key.name(cx).is_some(),
                "an app-level token",
            ),
            (kind.is_send_only() || self.model.settled(cx), "a model"),
        ])
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let messenger = self.written(cx);
        let (gateway, edits) = (self.shell.gateway.clone(), self.edits.clone());
        forms::save_settings(
            self,
            &gateway,
            "Saving the messenger",
            |settings| forms::put(&mut settings.messengers, edits.as_ref(), messenger),
            window,
            cx,
            |_, _, _| {},
        );
    }
}

impl Render for MessengerForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let kind = self.kind;
        let mut fields = forms::fields();
        if self.edits.is_none() {
            let kinds = MessengerKind::ALL.map(|kind| (kind, kind.label().into()));
            let this = this.clone();
            let service = ui::choice("Service", &kind, kinds.to_vec(), move |kind, window, cx| {
                this.update(cx, |form, cx| form.choose(kind, window, cx))
                    .ok();
            });
            fields = fields
                .child(forms::field(
                    "Service",
                    Some(setup(kind)),
                    div().flex().child(service),
                    cx,
                ))
                .child(forms::line_field(
                    "Name",
                    Some("Agents post to it by this name."),
                    &self.name,
                    cx,
                ));
        }
        let Server {
            label,
            hint,
            example,
        } = server(kind);
        self.server
            .update(cx, |field, cx| field.set_placeholder(example, window, cx));
        let server = forms::line_field(label, hint, &self.server, cx);
        // Where the service has a server of its own, another is the exception.
        let usual = kind.default_endpoint().is_some();
        let another = || {
            let words = "Use another server…";
            let open =
                |form: &mut Self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>| {
                    form.elsewhere = true;
                    form.server.update(cx, |field, cx| field.focus(window, cx));
                    cx.notify();
                };
            let button = ui::button(
                "messenger",
                words,
                ButtonVariant::Ghost,
                true,
                cx.listener(open),
            );
            div().flex().child(button)
        };
        let (first, last) = match (usual, self.elsewhere) {
            (false, _) => (Some(server), None),
            (true, true) => (None, Some(server)),
            (true, false) => (None, Some(another())),
        };
        fields = fields.children(first);
        if let Some((label, hint)) = login(kind) {
            fields = fields.child(forms::line_field(label, Some(hint), &self.login, cx));
        }
        let called = forms::written(&self.name, cx);
        let origin = self.endpoint(cx);
        let titled = kind.needs_app_credential();
        if kind.needs_credential() {
            let key = pick::For {
                origin: origin.clone(),
                also: None,
                label: &called,
                optional: false,
            };
            self.key.title = if titled { "Bot token" } else { "Key" };
            fields = fields.child(self.key.field(|form: &mut Self| &mut form.key, &key, cx));
        }
        if titled {
            let key = pick::For {
                origin,
                also: None,
                label: &format!("{called} app"),
                optional: false,
            };
            self.app_key.title = "App-level token";
            let field = self
                .app_key
                .field(|form: &mut Self| &mut form.app_key, &key, cx);
            fields = fields.child(field);
        }
        fields = fields.children(last);
        if kind.is_send_only() {
            let formats = WebhookFormat::ALL.map(|format| (format, format.label().into()));
            let this = this.clone();
            let format = ui::choice(
                "Message format",
                &self.format,
                formats.to_vec(),
                move |format, _, cx| {
                    this.update(cx, |form, cx| {
                        form.format = format;
                        cx.notify();
                    })
                    .ok();
                },
            );
            fields = fields.child(forms::field(
                "Message format",
                None,
                div().flex().child(format),
                cx,
            ));
        } else {
            fields = fields.child(self.conversations(cx));
        }
        if self.edits.is_none() {
            let words = if kind.is_send_only() {
                "Turn it on"
            } else {
                "Turn it on. Nobody is let in until you allow them."
            };
            fields = fields.child(ui::check(words, self.on, move |on, _, cx| {
                this.update(cx, |form, cx| {
                    form.on = *on;
                    cx.notify();
                })
                .ok();
            }));
        }
        let verb = if self.edits.is_some() { "Save" } else { "Add" };
        fields.child(forms::footer(self, verb, cx))
    }
}

impl MessengerForm {
    /// What the conversations of its chats start with.
    fn conversations(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let this = cx.entity().downgrade();
        let modes: Vec<(Mode, SharedString)> = Mode::ALL
            .into_iter()
            .map(|mode| (mode, mode.label().into()))
            .collect();
        let mode = ui::choice("Mode", &self.mode, modes, move |mode, _, cx| {
            this.update(cx, |form, cx| {
                form.mode = mode;
                cx.notify();
            })
            .ok();
        });
        self.model
            .fields(cx)
            .child(forms::field("Mode", None, div().flex().child(mode), cx))
    }
}
