//! Health checks: the report of `agent206 doctor`, and the repairs it offers.
//! Checking starts nothing and changes nothing; each repair is made only when
//! its button is pressed.
use crate::gateway::{self, Gateway};
use crate::ui::{self, Colors, Shades as _, Tone};
use a206_core::doctor::{Check, DoctorReport, Health, Repair};
use a206_core::words::sentence_case;
use a206_core::{Command, ErrorReport, GatewayTarget};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, Icon, IconSize};
use gpui_kit::prelude::*;
use gpui_kit::{Context, Div, Entity, SharedString, Window, div};

pub struct HealthChecks {
    gateway: Entity<Gateway>,
    report: Option<DoctorReport>,
    failure: Option<ErrorReport>,
    /// A check or a repair is under way.
    busy: bool,
}

/// How a finding is shown.
fn mark(health: Health) -> (IconName, Tone, &'static str) {
    match health {
        Health::Ok => (IconName::Check, Tone::Success, "Good"),
        Health::Warning => (IconName::Warning, Tone::Warning, "Could be better"),
        Health::Unknown => (IconName::Help, Tone::Neutral, "Not known"),
        Health::Problem => (IconName::Error, Tone::Danger, "Needs fixing"),
    }
}

impl HealthChecks {
    pub fn new(gateway: Entity<Gateway>) -> Self {
        Self {
            gateway,
            report: None,
            failure: None,
            busy: false,
        }
    }

    /// The gateway the window shows, or none when it has none.
    fn target(&self, cx: &Context<Self>) -> Option<GatewayTarget> {
        self.gateway.read(cx).target.clone()
    }

    fn run(&mut self, cx: &mut Context<Self>) {
        let Some(profile) = self.gateway.read(cx).profile.clone() else {
            return;
        };
        let target = self.target(cx);
        self.busy = true;
        self.failure = None;
        cx.spawn(async move |this, cx| {
            let report = profile.examine(target).await;
            this.update(cx, |this, cx| {
                this.busy = false;
                match report {
                    Ok(report) => this.report = Some(report),
                    Err(report) => this.failure = Some(report),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn repair(&mut self, repair: Repair, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = true;
        self.failure = None;
        cx.notify();
        if let Repair::RefreshCatalog { provider, .. } = repair {
            let gateway = self.gateway.clone();
            gateway::change(
                &gateway,
                "Reading the models",
                Command::RefreshCatalog { provider },
                window,
                cx,
                |this, answer, _, cx| this.repaired(answer.map(drop), cx),
            );
            return;
        }
        let Some(profile) = self.gateway.read(cx).profile.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let answer = profile.repair(repair).await;
            this.update(cx, |this, cx| this.repaired(answer, cx)).ok();
        })
        .detach();
    }

    /// See what is left after a repair, or show why it was not made.
    fn repaired(&mut self, answer: Result<(), ErrorReport>, cx: &mut Context<Self>) {
        self.busy = false;
        match answer {
            Ok(()) => self.run(cx),
            Err(report) => self.failure = Some(report),
        }
        cx.notify();
    }

    fn found(check: &Check, cx: &Context<Self>) -> Div {
        let (icon, tone, words) = mark(check.health);
        let c = Colors::of(cx);
        let finding = sentence_case(&check.finding.to_string());
        let recovery = check
            .finding
            .recovery()
            .filter(|_| matches!(check.health, Health::Warning | Health::Problem));
        div()
            .flex()
            .items_start()
            .gap_2()
            .py_1()
            .text_sm()
            .child(
                div().pt_0p5().child(
                    Icon::new(SharedString::from(format!("health-{finding}")), icon)
                        .size(IconSize::Sm)
                        .color(tone.text(&c))
                        .label(ui::name(words)),
                ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(finding)
                    .children(
                        recovery.map(|recovery| ui::small(recovery, cx).font_family(ui::mono(cx))),
                    )
                    .children(
                        check
                            .error
                            .as_ref()
                            .map(|error| ui::small(format!("{error:#}"), cx)),
                    ),
            )
    }
}

impl Render for HealthChecks {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let checked = self.report.is_some();
        let label = match (self.busy, checked) {
            (true, _) => "Checking",
            (false, true) => "Check again",
            (false, false) => "Check",
        };
        let run = ui::button(
            "health",
            label,
            ButtonVariant::Secondary,
            !self.busy,
            cx.listener(|this, _, _, cx| this.run(cx)),
        );
        let mut body = div().flex().flex_col();
        match &self.report {
            None => {
                body = body.child(ui::muted(
                    "Looks at the profile, the gateway, the vault and the providers. Changes nothing.",
                    cx,
                ));
            }
            Some(report) => {
                let mut checks: Vec<&Check> = report.checks.iter().collect();
                // What needs the user first.
                checks.sort_by_key(|check| std::cmp::Reverse(check.health));
                body = body.children(checks.into_iter().map(|check| Self::found(check, cx)));
                for repair in &report.repairs {
                    let made = repair.clone();
                    body = body.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .py_1()
                            .text_sm()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(sentence_case(&repair.to_string())),
                            )
                            .child(ui::button(
                                repair,
                                "Repair",
                                ButtonVariant::Secondary,
                                !self.busy,
                                cx.listener(move |this, _, window, cx| {
                                    this.repair(made.clone(), window, cx);
                                }),
                            )),
                    );
                }
            }
        }
        body = body.children(
            self.failure
                .as_ref()
                .map(|report| ui::problem("Not done", report, cx)),
        );
        ui::card_with("Health", Some(run), body, cx)
    }
}
