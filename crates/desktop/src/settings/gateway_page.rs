//! Gateway: where it runs, whether it is up, and starting or stopping it.
use crate::app::link_tone;
use crate::gateway::{Gateway, Link};
use crate::gateways::{self, HealthChecks, Paired};
use crate::pages::Shell;
use crate::ui::{self, Colors};
use a206_core::{GatewayAction, GatewayInfo};
use future_css_gpui::IconName;
use future_css_gpui::components::{Button, ButtonSize, ButtonVariant};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Entity, SharedString, Window, div};

/// What stopping or restarting interrupts.
const INTERRUPTS: &str =
    "Every client loses it, and running replies, downloads and local models stop.";

pub fn render<T: 'static>(
    shell: &Shell,
    paired: &Entity<Paired>,
    health: &Entity<HealthChecks>,
    cx: &mut Context<T>,
) -> impl IntoElement {
    let gateway = &shell.gateway;
    let g = gateway.read(cx);
    let link = g.link.clone();
    let info = g.report.as_ref().and_then(|r| r.info.clone());
    let name = g
        .name
        .clone()
        .unwrap_or_else(|| "Named on the command line".to_owned());
    let place = g.place();
    let (pending, draining) = waits(g);
    let (busy, offered) = (g.busy, offers(g));
    let set_up = !matches!(link, Link::NotSetUp(_));
    let failure = match &link {
        Link::Offline(Some(report)) | Link::NotSetUp(Some(report)) => Some(format!("{report:#}")),
        // It answers, but the last thing asked of it failed.
        Link::Connected | Link::Stopped => g
            .report
            .as_ref()
            .and_then(|report| report.failure_report())
            .map(|report| format!("The last restart failed: {report:#}")),
        _ => None,
    };
    let tone = link_tone(&link);
    let mut details = div().flex().flex_col().gap_1().child(ui::field_row(
        "Status",
        ui::status_pill(link.label(), tone, cx),
        cx,
    ));
    if set_up {
        details = details
            .child(ui::field_row("Name", SharedString::from(name), cx))
            .child(ui::field_row("Runs on", SharedString::from(place), cx));
    } else {
        details = details.child(ui::muted("Choose where your agents run.", cx));
    }
    if let Some(info) = &info {
        let outdated = info.is_outdated(a206_core::BUILD_ID);
        let replaced = info.executable_replaced;
        for (label, value) in facts(info) {
            if label == "Build" && (outdated || replaced) {
                let mut row = div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(SharedString::from(value));
                if outdated {
                    row = row.child(ui::status_pill("Out of date", crate::ui::Tone::Warning, cx));
                }
                if replaced {
                    row = row.child(ui::status_pill(
                        "Executable replaced",
                        crate::ui::Tone::Warning,
                        cx,
                    ));
                }
                details = details.child(ui::field_row(label, row, cx));
            } else {
                details = details.child(ui::field_row(label, SharedString::from(value), cx));
            }
        }
        if outdated {
            let notice = if g.local {
                format!(
                    "This gateway is running an older build than this app ({}). Restart the gateway to enable new features.",
                    a206_core::BUILD_ID
                )
            } else {
                format!(
                    "Remote gateway is running a different build than this app ({}). Update the remote binary, then restart the gateway.",
                    a206_core::BUILD_ID
                )
            };
            details = details.child(
                div()
                    .text_sm()
                    .text_color(Colors::of(cx).warning_text)
                    .child(notice),
            );
        } else if replaced {
            let notice = if g.local {
                "This gateway's executable was replaced or removed on disk. Restart the gateway so sandboxes and agent sign-in can run."
            } else {
                "The remote gateway's executable was replaced or removed on disk. Restart the remote gateway so sandboxes and agent sign-in can run."
            };
            details = details.child(
                div()
                    .text_sm()
                    .text_color(Colors::of(cx).warning_text)
                    .child(notice),
            );
        }
    }
    if pending {
        details = details.child(ui::muted("Restarts once running work finishes.", cx));
    } else if draining {
        details = details.child(ui::muted("Takes no new work.", cx));
    }
    if let Some(failure) = failure {
        details = details.child(
            div()
                .text_sm()
                .text_color(Colors::of(cx).danger_text)
                .child(failure),
        );
    }
    let mut actions = div().flex().gap_2();
    if set_up {
        for offer in offered {
            actions = actions.child(button(gateway, offer, busy));
        }
    } else if g.known.is_empty() {
        let shell = shell.clone();
        actions = actions.child(ui::button(
            "gateway",
            "Set up a gateway…",
            ButtonVariant::Primary,
            true,
            move |_, window, cx| gateways::first(&shell, None, window, cx),
        ));
    }
    ui::page(
        "gateway-page",
        IconName::Globe,
        "Gateway",
        actions,
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(ui::card("This window's gateway", details, cx))
            .children(gateways::card(shell, cx))
            .children(paired.read(cx).known(cx).then(|| paired.clone()))
            .child(health.clone()),
        cx,
    )
}

fn facts(info: &GatewayInfo) -> Vec<(&'static str, String)> {
    let mut facts = vec![
        ("Version", info.version.clone()),
        ("Protocol", info.protocol.to_string()),
        (
            "Build",
            info.build
                .clone()
                .unwrap_or_else(|| "Not reported (older build)".to_owned()),
        ),
        ("Up for", uptime(info.uptime_seconds)),
        ("Running replies", info.active_runs.to_string()),
        ("Downloads", info.active_downloads.to_string()),
    ];
    if let Some(accepting) = info.accepting_work {
        facts.push((
            "Accepting work",
            if accepting { "Yes" } else { "No (draining)" }.to_owned(),
        ));
    }
    if let Some(paired) = info.vault_paired {
        facts.push((
            "Vault",
            if paired { "Paired" } else { "Not paired" }.to_owned(),
        ));
    }
    facts.push(("Data folder", info.data_dir.clone()));
    facts.push(("Process", info.pid.to_string()));
    facts
}

/// One thing to do to the gateway, as the page offers it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Offer {
    pub action: GatewayAction,
    label: &'static str,
    pub icon: IconName,
    variant: ButtonVariant,
    /// Asks first, since it interrupts work.
    confirm: Option<&'static str>,
}

/// Whether it waits to restart, and whether it takes no new work.
fn waits(gateway: &Gateway) -> (bool, bool) {
    let Some(report) = &gateway.report else {
        return (false, false);
    };
    let refuses = |info: &GatewayInfo| info.accepting_work == Some(false);
    let pending = report.pending_restart;
    (
        pending,
        pending || report.info.as_ref().is_some_and(refuses),
    )
}

#[cfg(test)]
impl Offer {
    /// One for each thing that can be done to a gateway.
    pub fn all() -> Vec<Self> {
        let at = [
            (Link::Offline(None), 0, false),
            (Link::Connected, 1, false),
            (Link::Connected, 1, true),
        ];
        let mut all: Vec<Self> = vec![];
        for (link, work, draining) in at {
            for offer in sensible(&link, work, draining, draining) {
                if all.iter().all(|known| known.action != offer.action) {
                    all.push(offer);
                }
            }
        }
        all
    }
}

/// What can be done to `gateway` now.
pub fn offers(gateway: &Gateway) -> Vec<Offer> {
    let info = gateway.report.as_ref().and_then(|r| r.info.as_ref());
    let work = info.map_or(0, GatewayInfo::active_work);
    let (pending, draining) = waits(gateway);
    sensible(&gateway.link, work, pending, draining)
}

/// The actions that make sense then.
fn sensible(link: &Link, work: usize, pending: bool, draining: bool) -> Vec<Offer> {
    let start = Offer {
        action: GatewayAction::Start,
        label: "Start",
        icon: IconName::Play,
        variant: ButtonVariant::Primary,
        confirm: None,
    };
    let reconnect = Offer {
        action: GatewayAction::Reconnect,
        label: "Reconnect",
        icon: IconName::Link,
        variant: ButtonVariant::Secondary,
        confirm: None,
    };
    let when_idle = Offer {
        action: GatewayAction::RestartWhenIdle,
        label: "Restart when idle",
        icon: IconName::Clock,
        variant: ButtonVariant::Secondary,
        confirm: None,
    };
    let resume = Offer {
        action: GatewayAction::CancelRestart,
        label: if pending {
            "Cancel restart"
        } else {
            "Take new work"
        },
        icon: IconName::Undo,
        variant: ButtonVariant::Secondary,
        confirm: None,
    };
    let restart = Offer {
        action: GatewayAction::Restart,
        label: if work > 0 { "Restart now" } else { "Restart" },
        icon: IconName::Refresh,
        variant: ButtonVariant::Secondary,
        confirm: Some("Restart the gateway?"),
    };
    let stop = Offer {
        action: GatewayAction::Stop,
        label: "Stop",
        icon: IconName::Stop,
        variant: ButtonVariant::Danger,
        confirm: Some("Stop the gateway?"),
    };
    match link {
        Link::NotSetUp(_) | Link::Connecting => vec![],
        Link::Stopped => vec![start],
        Link::Offline(_) => vec![start, reconnect],
        Link::Connected => {
            let mut offers = vec![];
            if draining {
                if !pending && work > 0 {
                    offers.push(when_idle);
                }
                offers.push(resume);
            } else if work > 0 {
                offers.push(when_idle);
            }
            if !(pending && work == 0) {
                offers.push(restart);
            }
            offers.push(stop);
            offers
        }
    }
}

fn button(gateway: &Entity<Gateway>, offer: Offer, busy: Option<GatewayAction>) -> AnyElement {
    let gateway = gateway.clone();
    let action = offer.action;
    let selector = offer.label;
    div()
        .debug_selector(move || selector.to_owned())
        .child(
            Button::new(
                SharedString::from(format!("gateway-{}", offer.label)),
                offer.label,
            )
            .variant(offer.variant)
            .size(ButtonSize::Sm)
            .leading_icon(offer.icon)
            .disabled(busy.is_some())
            .busy(busy == Some(action))
            .on_click(move |_, window, cx| perform(&gateway, offer, window, cx)),
        )
        .into_any_element()
}

/// Do what `offer` says, once the user confirms what interrupts work.
pub fn perform(gateway: &Entity<Gateway>, offer: Offer, window: &mut Window, cx: &mut App) {
    let (gateway, action) = (gateway.clone(), offer.action);
    let act = move |cx: &mut App| gateway.update(cx, |g, cx| g.control(action, cx));
    match offer.confirm {
        None => act(cx),
        Some(question) => ui::confirm(
            question,
            INTERRUPTS,
            offer.label,
            window,
            cx,
            move |_, cx| act(cx),
        ),
    }
}

fn uptime(seconds: u64) -> String {
    match seconds {
        0..=59 => format!("{seconds} s"),
        60..=3599 => format!("{} min", seconds / 60),
        3600..=86_399 => format!("{} h {} min", seconds / 3600, seconds % 3600 / 60),
        _ => format!("{} d {} h", seconds / 86_400, seconds % 86_400 / 3600),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_page_facts_and_offers_cover_legacy_build_and_unscheduled_drain() {
        let legacy: GatewayInfo = serde_json::from_value(serde_json::json!({
            "pid": 42,
            "version": "0.1.0",
            "protocol": 1,
            "uptime_seconds": 90,
            "data_dir": "/tmp/gw",
            "active_runs": 2,
            "active_downloads": 1,
            "accepting_work": false,
        }))
        .unwrap();
        let listed = facts(&legacy);
        assert!(listed.contains(&("Protocol", "1".to_owned())));
        assert!(listed.contains(&("Build", "Not reported (older build)".to_owned())));
        assert!(listed.contains(&("Accepting work", "No (draining)".to_owned())));

        // Unscheduled drain with active work offers Restart when idle, Take new work, Restart now, Stop.
        let unscheduled = sensible(&Link::Connected, 2, false, true);
        let actions: Vec<_> = unscheduled.iter().map(|o| o.action).collect();
        assert_eq!(
            actions,
            vec![
                GatewayAction::RestartWhenIdle,
                GatewayAction::CancelRestart,
                GatewayAction::Restart,
                GatewayAction::Stop,
            ]
        );

        // Pending restart once idle omits Restart to avoid racing the drain watcher.
        let pending_idle = sensible(&Link::Connected, 0, true, true);
        let pending_actions: Vec<_> = pending_idle.iter().map(|o| o.action).collect();
        assert_eq!(
            pending_actions,
            vec![GatewayAction::CancelRestart, GatewayAction::Stop]
        );
    }
}
