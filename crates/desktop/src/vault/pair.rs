//! Pairing: letting the gateway that runs use the vault. A gateway that
//! starts again has to be paired again.
use super::{Ask, Broker, Vault, change, unlock};
use crate::gateway::Gateway;
use crate::ui;
use a206_core::{BUILD_ID, ErrorReport, GatewayAction, GatewayInfo, GatewayPhase};
use a206_vault_channel::Status;
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, Window, div};

const PAIRING: &str = "Pairing the gateway";

/// What the running gateway says about itself.
pub fn running(gateway: &Gateway) -> Option<&GatewayInfo> {
    let report = gateway.report.as_ref()?;
    let info = report.info.as_ref();
    info.filter(|_| report.phase == GatewayPhase::Running)
}

/// The vault was just opened: let the running gateway use it. One of
/// another version than this app is to be restarted first, or it would have to
/// be paired twice.
pub fn after_opening(vault: &Entity<Vault>, window: &mut Window, cx: &mut App) {
    let gateway = vault.read(cx).gateway.clone();
    let info = running(gateway.read(cx));
    let paired = info.is_some_and(|info| info.vault_paired == Some(true));
    if !paired && info.is_some_and(|info| info.is_outdated(BUILD_ID)) {
        open(vault, window, cx);
        vault.update(cx, Vault::changed);
        return;
    }
    vault.update(cx, |vault, cx| {
        let Some(broker) = vault.broker() else {
            return;
        };
        cx.spawn(async move |vault, cx| {
            let paired = pair(&broker).await;
            vault
                .update(cx, |vault, cx| {
                    if let Err(report) = paired {
                        vault.tell(PAIRING, report, cx);
                    }
                    vault.changed(cx);
                })
                .ok();
        })
        .detach();
    });
}

async fn pair(broker: &Broker) -> Result<bool, ErrorReport> {
    broker.pair().await.map_err(|failure| failure.report)
}

/// What a gateway that cannot use the vault needs from the user.
#[derive(Debug, PartialEq, Eq)]
pub enum Need {
    Unlock,
    Pair,
}

/// What the gateway needs, and the process that needs it: `None` while it can
/// use the vault, or there is no vault to use.
pub fn need(gateway: &Gateway, status: Option<&Status>) -> Option<(u32, Need)> {
    let info = running(gateway)?;
    let status = status.filter(|status| status.exists)?;
    if info.vault_paired != Some(false) {
        return None;
    }
    let need = if status.unlocked {
        Need::Pair
    } else {
        Need::Unlock
    };
    Some((info.pid, need))
}

/// Ask the user for what the gateway needs.
pub fn ask(vault: &Entity<Vault>, need: &Need, window: &mut Window, cx: &mut App) {
    match need {
        Need::Unlock => unlock::open(
            vault,
            Some("Agents cannot use saved keys until you do."),
            window,
            cx,
        ),
        Need::Pair => open(vault, window, cx),
    }
}

pub fn open(vault: &Entity<Vault>, window: &mut Window, cx: &mut App) {
    let gateway = vault.read(cx).gateway.clone();
    let view = cx.new(|cx| {
        cx.observe_in(&gateway, window, Pairing::follow).detach();
        cx.observe(vault, |_, _, cx| cx.notify()).detach();
        Pairing {
            vault: vault.clone(),
            gateway: gateway.clone(),
            replaces: None,
            busy: false,
            failure: None,
        }
    });
    ui::show(
        |_| "Let the gateway use the vault".into(),
        460.,
        view,
        window,
        cx,
    );
}

struct Pairing {
    vault: Entity<Vault>,
    gateway: Entity<Gateway>,
    /// The process a restarted gateway replaces, which is paired once it is
    /// there.
    replaces: Option<u32>,
    busy: bool,
    failure: Option<ErrorReport>,
}

impl Pairing {
    /// The gateway reported: the restarted one may be there.
    fn follow(&mut self, _: Entity<Gateway>, window: &mut Window, cx: &mut Context<Self>) {
        let gateway = self.gateway.read(cx);
        let there = running(gateway).map(|info| info.pid);
        let failed = gateway.busy.is_none() && gateway.failure.is_some();
        match (self.replaces, there) {
            (Some(old), Some(new)) if old != new => {
                self.replaces = None;
                self.pair(window, cx);
            }
            // The window's banner says why it was not restarted.
            (Some(_), _) if failed => self.replaces = None,
            _ => {}
        }
        cx.notify();
    }

    fn pair(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.busy, true) {
            return;
        }
        self.failure = None;
        let vault = self.vault.clone();
        change(
            &vault,
            PAIRING,
            Ask::Pair,
            window,
            cx,
            |this, answer, window, cx| {
                this.busy = false;
                match answer {
                    Some(Ok(_)) => window.close_dialog(cx),
                    Some(Err(failure)) => this.failure = Some(failure.report),
                    None => {}
                }
            },
        );
        cx.notify();
    }

    fn restart(&mut self, pid: u32, work: usize, cx: &mut Context<Self>) {
        self.replaces = Some(pid);
        let action = if work > 0 {
            GatewayAction::RestartWhenIdle
        } else {
            GatewayAction::Restart
        };
        self.gateway.update(cx, |gateway, cx| {
            gateway.failure = None;
            gateway.control(action, cx);
        });
        cx.notify();
    }
}

impl Render for Pairing {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let info = running(self.gateway.read(cx)).cloned();
        let old = info.as_ref().filter(|info| info.is_outdated(BUILD_ID));
        let old = old.map(|info| (info.pid, info.active_work()));
        let waiting = self.replaces.is_some();
        let says = match (&info, old) {
            _ if waiting => "Waiting for the gateway to restart…",
            (None, _) => "The gateway is not running.",
            (Some(info), _) if info.vault_paired == Some(true) => "The gateway can use the vault.",
            (_, Some((_, 0))) => {
                "The gateway runs another version than this app. Restart it first, or it needs pairing again afterwards."
            }
            (_, Some(_)) => {
                "The gateway runs another version than this app. Restarting waits for running work, then pairs it."
            }
            _ => {
                "It started again since it was last paired. Until then agents cannot use saved keys."
            }
        };
        let there = info.is_some_and(|info| info.vault_paired != Some(true));
        let ready = there && !self.busy && !waiting;
        let mut actions = div().flex().justify_end().gap_2().child(ui::button(
            "pairing",
            if there { "Not now" } else { "Close" },
            ButtonVariant::Ghost,
            true,
            |_, window, cx| window.close_dialog(cx),
        ));
        let direct = if old.is_some() {
            ButtonVariant::Secondary
        } else {
            ButtonVariant::Primary
        };
        if there {
            actions = actions.child(ui::button(
                "pairing",
                "Pair",
                direct,
                ready,
                cx.listener(|this, _, window, cx| this.pair(window, cx)),
            ));
        }
        if let Some((pid, work)) = old.filter(|_| there) {
            actions = actions.child(ui::button(
                "pairing",
                "Restart and pair",
                ButtonVariant::Primary,
                ready,
                cx.listener(move |this, _, _, cx| this.restart(pid, work, cx)),
            ));
        }
        let failure = self.failure.as_ref();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .text_sm()
            .child(says)
            .children(failure.map(|report| ui::problem("Not paired", report, cx)))
            .child(actions)
    }
}
