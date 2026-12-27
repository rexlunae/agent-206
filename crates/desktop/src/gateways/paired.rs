//! The gateways paired with the one this window shows (FED-001): each known
//! by a name and by the key whose fingerprint the user confirmed.
use crate::forms::{self, Form, Saving};
use crate::gateway::{self, Fresh, Gateway};
use crate::ui;
use a206_core::peers::{Peer, PeerKeyError, peer_key};
use a206_core::{Command, ErrorReport, Reply, valid_gateway_name};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, Icon, IconSize};
use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ClickEvent, Context, Entity, SharedString, WeakEntity, Window, div,
};

pub fn peers(reply: Reply) -> Result<Vec<Peer>, ErrorReport> {
    match reply {
        Reply::Peers(peers) => Ok(peers),
        _ => Err(gateway::unexpected("the paired gateways")),
    }
}

/// The card on the Gateway page.
pub struct Paired {
    gateway: Entity<Gateway>,
    peers: Fresh<Vec<Peer>>,
    /// Why one was not unpaired.
    failure: Option<ErrorReport>,
}

impl Paired {
    pub fn new(gateway: Entity<Gateway>, cx: &mut Context<Self>) -> Self {
        cx.observe(&gateway, |_, _, cx| cx.notify()).detach();
        Self {
            gateway,
            peers: Fresh::default(),
            failure: None,
        }
    }

    /// Whether the gateway can be asked, once it said what it is. Nothing
    /// tells of pairing itself: what is looked for came later, and a gateway
    /// that does not know the command may hang up.
    pub fn known(&self, cx: &App) -> Option<bool> {
        let report = self.gateway.read(cx).report.as_ref()?;
        report.info.as_ref().map(|info| info.model_sources)
    }

    fn pair(&self, window: &mut Window, cx: &mut Context<Self>) {
        let (gateway, card) = (self.gateway.clone(), cx.entity().downgrade());
        let form = cx.new(|cx| Pair {
            gateway,
            card,
            name: forms::line("", "", window, cx),
            key: forms::line("", "ssh-ed25519 …", window, cx),
            confirmed: None,
            saving: Saving::default(),
        });
        forms::open("Pair a gateway", 560., form, window, cx);
    }

    fn unpair(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (this, name) = (cx.entity().downgrade(), name.to_owned());
        ui::confirm(
            format!("Unpair {name}?"),
            "It is refused from then on. To pair it again, you confirm its fingerprint again.",
            "Unpair",
            window,
            cx,
            move |window, cx| {
                let command = Command::UnpairPeer { name: name.clone() };
                this.update(cx, |this, cx| {
                    this.failure = None;
                    let gateway = this.gateway.clone();
                    gateway::change(
                        &gateway,
                        "Unpairing the gateway",
                        command,
                        window,
                        cx,
                        |this, result, _, _| {
                            this.failure = result.err();
                            this.peers.again();
                        },
                    );
                })
                .ok();
            },
        );
    }

    fn row(&self, peer: &Peer, ready: bool, cx: &mut Context<Self>) -> AnyElement {
        let name = peer.name.clone();
        let id = SharedString::from(format!("paired-{name}"));
        let unpair = cx.listener({
            let name = name.clone();
            move |this, _: &ClickEvent, window, cx| this.unpair(&name, window, cx)
        });
        div()
            .id(id.clone())
            .flex()
            .items_center()
            .gap_2()
            .min_h_9()
            .py_1()
            .text_sm()
            .child(
                Icon::new(format!("{id}-icon"), IconName::Link)
                    .size(IconSize::Sm)
                    .decorative(),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(name.clone())
                    .child(ui::small(peer.fingerprint.clone(), cx).font_family(ui::mono(cx))),
            )
            .child(ui::small(format!("Paired {}", ui::ago(peer.paired_at)), cx).flex_none())
            .child(ui::button(
                name,
                "Unpair…",
                ButtonVariant::Secondary,
                ready,
                unpair,
            ))
            .into_any_element()
    }
}

impl Render for Paired {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.known(cx) != Some(true) {
            let words = "Update this gateway to see and change those it is paired with.";
            let words = ui::marked("paired:unknown", ui::muted(words, cx));
            return ui::card("Paired gateways", words, cx);
        }
        let gateway = self.gateway.clone();
        gateway::keep_fresh(
            self,
            &gateway,
            |this| &mut this.peers,
            |_| Command::Peers,
            peers,
            cx,
        );
        let ready = gateway.read(cx).ready();
        let peers = self.peers.value.clone().unwrap_or_default();
        let rows: Vec<_> = peers.iter().map(|peer| self.row(peer, ready, cx)).collect();
        let words =
            "Other gateways, each known by its key. They cannot send tickets to this one yet.";
        let pair = ui::button(
            "paired",
            "Pair a gateway…",
            ButtonVariant::Secondary,
            ready,
            cx.listener(|this, _, window, cx| this.pair(window, cx)),
        );
        let failures = [
            ("Paired gateways were not read", &self.peers.failure),
            ("It is still paired", &self.failure),
        ];
        let body = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(ui::muted(words, cx))
            .children(rows)
            .children(failures.into_iter().filter_map(|(what, failure)| {
                let report = failure.as_ref()?;
                Some(ui::problem(what, report, cx))
            }));
        ui::card_with("Paired gateways", Some(pair), body, cx)
    }
}

/// The form that pairs one, once the user compared its fingerprint.
struct Pair {
    gateway: Entity<Gateway>,
    card: WeakEntity<Paired>,
    name: Entity<InputState>,
    key: Entity<InputState>,
    /// The fingerprint the user said is the other gateway's: another key's
    /// is to be confirmed anew.
    confirmed: Option<String>,
    saving: Saving,
}

impl Pair {
    /// The key's fingerprint, or why it is no key; nothing before one is
    /// written.
    fn fingerprint(&self, cx: &App) -> Option<Result<String, PeerKeyError>> {
        let key = forms::written(&self.key, cx);
        (!key.is_empty()).then(|| peer_key(&key).map(|(_, fingerprint)| fingerprint))
    }
}

impl Form for Pair {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        let fingerprint = self.fingerprint(cx).and_then(Result::ok);
        let named = valid_gateway_name(&forms::written(&self.name, cx));
        forms::lacking([
            (named, "a name"),
            (fingerprint.is_some(), "its key"),
            (
                fingerprint.is_none() || self.confirmed == fingerprint,
                "its fingerprint compared",
            ),
        ])
    }

    fn refused(&self) -> &'static str {
        "Not paired"
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(fingerprint) = self.confirmed.clone() else {
            return;
        };
        let command = Command::PairPeer {
            name: forms::written(&self.name, cx),
            key: forms::written(&self.key, cx),
            fingerprint,
        };
        let gateway = self.gateway.clone();
        forms::save(
            self,
            &gateway,
            "Pairing the gateway",
            command,
            window,
            cx,
            |form, _, cx| {
                form.card
                    .update(cx, |card, cx| {
                        card.peers.again();
                        cx.notify();
                    })
                    .ok();
            },
        );
    }
}

impl Render for Pair {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let compare = self.fingerprint(cx).map(|fingerprint| match fingerprint {
            Err(why) => {
                let color = ui::Colors::of(cx).danger_text;
                let words = a206_core::words::sentence_case(&why.to_string());
                div().text_sm().text_color(color).child(words)
            }
            Ok(fingerprint) => {
                let shown = fingerprint.clone();
                let same = ui::check(
                    "The other gateway shows the same fingerprint",
                    self.confirmed.as_ref() == Some(&fingerprint),
                    cx.listener(move |form, on: &bool, _, cx| {
                        form.confirmed = on.then(|| fingerprint.clone());
                        cx.notify();
                    }),
                );
                forms::field("Its fingerprint", None, ui::code(shown, cx), cx).child(same)
            }
        });
        forms::fields()
            .child(forms::line_field(
                "Name",
                Some("Lowercase letters, digits, - and _"),
                &self.name,
                cx,
            ))
            .child(forms::line_field(
                "Its public key",
                Some("The whole line, as its owner gives it to you"),
                &self.key,
                cx,
            ))
            .children(compare)
            .child(forms::footer(self, "Pair", cx))
    }
}
