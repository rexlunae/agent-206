//! Letting other programs use an engine that runs inside Agent 206: where it
//! answers them, with which key, and which APIs.
use crate::forms;
use crate::pages::Shell;
use crate::ui;
use crate::vault::pick::{self, KeyPick};
use a206_core::joshua::JoshuaExposureError;
use a206_core::joshua::draft::{DEFAULT_LISTEN, exposure};
use a206_core::{JoshuaApi, JoshuaExposure, JoshuaExposureTls};
use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, Window, div};
use std::collections::BTreeSet;

/// How other programs connect.
#[derive(Clone, Copy, PartialEq)]
enum Tls {
    Generated,
    Files,
    Off,
}

pub struct Outside {
    on: bool,
    listen: Entity<InputState>,
    names: Entity<InputState>,
    apis: BTreeSet<JoshuaApi>,
    key: KeyPick,
    tls: Tls,
    cert: Entity<InputState>,
    private: Entity<InputState>,
}

impl Outside {
    pub fn new(
        shell: &Shell,
        from: Option<&JoshuaExposure>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (tls, cert, private) = match from.map(|from| &from.tls) {
            Some(JoshuaExposureTls::Files { cert, key }) => (Tls::Files, cert.clone(), key.clone()),
            Some(JoshuaExposureTls::Off) => (Tls::Off, String::new(), String::new()),
            Some(JoshuaExposureTls::Generated) | None => {
                (Tls::Generated, String::new(), String::new())
            }
        };
        let listen = from.map_or(DEFAULT_LISTEN.to_owned(), |from| from.listen.clone());
        let names = from.map(|from| from.names.join(", ")).unwrap_or_default();
        let apis = from.map_or(JoshuaApi::COMPATIBLE.to_vec(), |from| from.apis.clone());
        let mut key = KeyPick::new(&shell.vault, from.map(|f| f.credential.clone()), window, cx);
        key.title = "Key they send";
        key.hint = Some("It stays in the vault, which checks the one they send.");
        Self {
            on: from.is_some(),
            listen: forms::line(listen, DEFAULT_LISTEN, window, cx),
            names: forms::line(names, "workstation.local, 192.168.1.20", window, cx),
            apis: apis.into_iter().collect(),
            key,
            tls,
            cert: forms::line(cert, "/etc/ssl/engine.pem", window, cx),
            private: forms::line(private, "/etc/ssl/engine.key", window, cx),
        }
    }

    /// What is still missing before other programs can be let in.
    pub fn lacks(&self, cx: &App) -> Option<&'static str> {
        Some(match self.value(cx)?.validate().err()? {
            JoshuaExposureError::Listen(_) => "an address and port to listen on",
            JoshuaExposureError::NoApis => "an API for other programs",
            JoshuaExposureError::NoCredential => "a key for other programs",
            JoshuaExposureError::PlainHttp(_) => "HTTPS, or an address on this computer only",
            JoshuaExposureError::TlsFiles => "a certificate and its key file",
            JoshuaExposureError::NotEmbedded => "an engine inside Agent 206",
            JoshuaExposureError::NoNames(_) => "the names other programs use",
            JoshuaExposureError::Name(_) => "names that are hosts or addresses",
        })
    }

    /// What is written, when other programs are let in.
    pub fn value(&self, cx: &App) -> Option<JoshuaExposure> {
        self.on.then(|| {
            let tls = match self.tls {
                Tls::Generated => JoshuaExposureTls::Generated,
                Tls::Off => JoshuaExposureTls::Off,
                Tls::Files => JoshuaExposureTls::Files {
                    cert: forms::written(&self.cert, cx),
                    key: forms::written(&self.private, cx),
                },
            };
            let apis: Vec<JoshuaApi> = self.apis.iter().copied().collect();
            exposure(
                &forms::written(&self.listen, cx),
                &forms::written(&self.names, cx),
                &apis,
                &self.key.name(cx).unwrap_or_default(),
                tls,
            )
        })
    }
}

impl Render for Outside {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let turn = ui::check(
            "Let other programs use this engine",
            self.on,
            cx.listener(|outside, on: &bool, _, cx| {
                outside.on = *on;
                cx.notify();
            }),
        );
        let mut fields = forms::fields().child(turn);
        let Some(value) = self.value(cx) else {
            return fields;
        };
        let listen = "Address and port. 0.0.0.0 is every network this computer is on.";
        let names = "Names or addresses of this computer, the first being the one to give them. Needed for 0.0.0.0.";
        fields = fields
            .child(forms::line_field(
                "Listen on",
                Some(listen),
                &self.listen,
                cx,
            ))
            .child(forms::line_field(
                "Names they use",
                Some(names),
                &self.names,
                cx,
            ));
        let key = pick::For {
            origin: value.origin().ok(),
            also: None,
            label: "Joshua for other programs",
            optional: false,
        };
        let key = self
            .key
            .field(|outside: &mut Self| &mut outside.key, &key, cx);
        let connections = vec![
            (Tls::Generated, "HTTPS, with a certificate made here".into()),
            (Tls::Files, "HTTPS, with my certificate".into()),
            (Tls::Off, "HTTP, on this computer only".into()),
        ];
        let connection = {
            let this = this.clone();
            ui::choice("Connection", &self.tls, connections, move |tls, _, cx| {
                this.update(cx, |outside, cx| {
                    outside.tls = tls;
                    cx.notify();
                })
                .ok();
            })
        };
        let connection = div().flex().child(connection);
        let connection = forms::field("Connection", None, connection, cx);
        fields = fields.child(
            div()
                .flex()
                .gap_4()
                .child(key.flex_1().min_w_0())
                .child(connection.flex_1().min_w_0()),
        );
        if self.tls == Tls::Files {
            fields = fields
                .child(forms::line_field(
                    "Certificate file",
                    Some("The chain, in PEM, on the gateway’s computer."),
                    &self.cert,
                    cx,
                ))
                .child(forms::line_field(
                    "Private key file",
                    None,
                    &self.private,
                    cx,
                ));
        }
        let changing = value.apis.iter().filter(|api| api.changes_server());
        let changing: Vec<&str> = changing.map(|api| api.label()).collect();
        let changing = (!changing.is_empty()).then(|| {
            let named = a206_core::words::listed(&changing);
            format!("{named}: other programs can change the engine with this.").into()
        });
        let apis = JoshuaApi::ALL.map(|api| (api, api.label()));
        let apis = ui::checks("API", apis, &self.apis, move |api, on, _, cx| {
            this.update(cx, |outside, cx| {
                if on {
                    outside.apis.insert(api);
                } else {
                    outside.apis.remove(&api);
                }
                cx.notify();
            })
            .ok();
        });
        fields.child(forms::field_with("APIs".into(), changing, apis, cx))
    }
}
