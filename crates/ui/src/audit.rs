//! What the pre-install audit found, beside the text the user reviews.
use a206_core::AuditReport;
use fc_dioxus::prelude::*;

/// Findings as a warning to check before approving; a clean report says what
/// the audit covers, since finding nothing does not make content safe.
#[component]
pub(crate) fn AuditFindings(report: AuditReport) -> Element {
    if report.is_clean() {
        return rsx! { Text { tone: TextTone::Muted, "The audit found none of the risky patterns it checks for. Review the text yourself as well." } };
    }
    rsx! {
        Alert { tone: AlertTone::Warning, title: rsx! { "Check before approving" },
            p { "The audit matched patterns that often appear in harmful instructions. They can be legitimate; read these places before you approve." }
            List { divided: true,
                for (index, finding) in report.findings.iter().enumerate() {
                    ListItem { key: "{index}", headline: rsx! { "{finding.rule.label()}" }, supporting: rsx! { "{finding.location.words()}" } }
                }
            }
            if report.more > 0 { Text { tone: TextTone::Muted, "And {report.more} more." } }
        }
    }
}
