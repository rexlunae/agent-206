//! What the audit of a package's text found, beside what the user reviews.
use crate::ui::{self, Colors};
use a206_core::AuditReport;
use gpui_kit::prelude::*;
use gpui_kit::{App, Div, FontWeight, div};

pub fn findings(report: &AuditReport, cx: &App) -> Div {
    if report.is_clean() {
        return ui::small(
            "The audit found none of the risky patterns it knows. Read it yourself as well.",
            cx,
        );
    }
    let c = Colors::of(cx);
    let found = report.findings.iter().map(|finding| {
        div()
            .flex()
            .gap_2()
            .child(div().flex_1().min_w_0().child(finding.rule.label()))
            .child(div().flex_none().text_xs().child(finding.location.words()))
    });
    div()
        .flex()
        .flex_col()
        .gap_1()
        .px_3()
        .py_2()
        .rounded_md()
        .bg(c.warning_subtle)
        .text_color(c.warning_text)
        .text_sm()
        .child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .child("Check these before you approve"),
        )
        .children(found)
        .when(report.more > 0, |list| {
            list.child(format!("And {} more.", report.more))
        })
}
