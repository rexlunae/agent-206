//! Gateway: where it runs, whether it is up, and starting or stopping it.
use crate::app::link_tone;
use crate::gateway::{Gateway, Link};
use crate::ui::{self, Colors};
use a206_core::{GatewayAction, GatewayInfo};
use future_css_gpui::IconName;
use future_css_gpui::components::{Button, ButtonSize, ButtonVariant};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Entity, SharedString, div};

/// What stopping or restarting interrupts.
const INTERRUPTS: &str =
    "Every client loses it, and running replies, downloads and local models stop.";

pub fn render<T: 'static>(gateway: &Entity<Gateway>, cx: &mut Context<T>) -> impl IntoElement {
    let g = gateway.read(cx);
    let link = g.link.clone();
    let info = g.report.as_ref().and_then(|r| r.info.clone());
    let name = g
        .name
        .clone()
        .unwrap_or_else(|| "Named on the command line".to_owned());
    let place = g.place.clone();
    let pending = g.report.as_ref().is_some_and(|r| r.pending_restart);
    let busy = g.busy;
    let draining = pending
        || info
            .as_ref()
            .is_some_and(|i| i.accepting_work == Some(false));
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
        details = details.child(ui::muted(
            "Set one up with `agent206 gateway setup`, then open this window again.",
            cx,
        ));
    }
    if let Some(info) = &info {
        for (label, value) in facts(info) {
            details = details.child(ui::field_row(label, SharedString::from(value), cx));
        }
        if info.is_outdated(a206_core::BUILD_ID) {
            details = details.child(
                div()
                    .text_sm()
                    .text_color(Colors::of(cx).warning_text)
                    .child(format!(
                        "This gateway is running an older build than this app ({}). Restart the gateway to enable new features.",
                        a206_core::BUILD_ID
                    )),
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
        let work = info.as_ref().map_or(0, GatewayInfo::active_work);
        for offer in offers(&link, work, pending, draining) {
            actions = actions.child(button(gateway, offer, busy));
        }
    }
    ui::page(
        "gateway-page",
        IconName::Globe,
        "Gateway",
        actions,
        ui::card("This window's gateway", details, cx),
        cx,
    )
}

fn facts(info: &GatewayInfo) -> Vec<(&'static str, String)> {
    let mut facts = vec![
        ("Version", info.version.clone()),
        ("Up for", uptime(info.uptime_seconds)),
        ("Running replies", info.active_runs.to_string()),
        ("Downloads", info.active_downloads.to_string()),
    ];
    if let Some(build) = &info.build {
        facts.push(("Build", build.clone()));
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

/// One thing the page offers to do to the gateway.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Offer {
    action: GatewayAction,
    label: &'static str,
    icon: IconName,
    variant: ButtonVariant,
    /// Asks first, since it interrupts work.
    confirm: Option<&'static str>,
}

/// The actions that make sense now.
fn offers(link: &Link, work: usize, pending: bool, draining: bool) -> Vec<Offer> {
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
                offers.push(resume);
            } else if work > 0 {
                offers.push(when_idle);
            }
            offers.extend([restart, stop]);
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
            .on_click(move |_, window, cx: &mut App| {
                let gateway = gateway.clone();
                match offer.confirm {
                    None => gateway.update(cx, |g, cx| g.control(action, cx)),
                    Some(question) => ui::confirm(
                        question,
                        INTERRUPTS,
                        offer.label,
                        window,
                        cx,
                        move |_, cx| gateway.update(cx, |g, cx| g.control(action, cx)),
                    ),
                }
            }),
        )
        .into_any_element()
}

fn uptime(seconds: u64) -> String {
    match seconds {
        0..=59 => format!("{seconds} s"),
        60..=3599 => format!("{} min", seconds / 60),
        3600..=86_399 => format!("{} h {} min", seconds / 3600, seconds % 3600 / 60),
        _ => format!("{} d {} h", seconds / 86_400, seconds % 86_400 / 3600),
    }
}
