//! The composer's compact context, balance and cost widgets.
use crate::{State, conversation::Selected};
use a206_core::Thread;
use fc_dioxus::prelude::*;

/// A token count in thousands past a thousand, or a dash when not reported.
fn short_tokens(value: Option<u64>) -> String {
    match value {
        Some(v) if v >= 1000 => format!("{:.1}k", v as f64 / 1000.0),
        Some(v) => v.to_string(),
        None => "—".into(),
    }
}

/// Context used and tools granted, then balance and cost; each opens the
/// conversation's `details` popover.
#[component]
pub(super) fn UsageWidgets(thread: Thread, details: Id) -> Element {
    let state = use_context::<State>();
    let snapshot = state.data.read();
    let selected = Selected::of(&snapshot, &thread);
    let limit = selected.model.and_then(|m| m.context_limit);
    let used = thread.usage.as_ref().and_then(|u| u.input_tokens);
    let context = selected.context_used(&thread);
    let context_label = format!("{} / {} ctx", short_tokens(used), short_tokens(limit));
    let catalog = selected.catalog;
    let balance_label = catalog
        .and_then(|c| c.token_balance)
        .map(|v| format!("{} tokens", short_tokens(Some(v))))
        .or_else(|| {
            catalog.and_then(|c| {
                c.balance.map(|v| {
                    format!(
                        "{v:.2} {}",
                        c.balance_currency.as_deref().unwrap_or("units")
                    )
                })
            })
        })
        .unwrap_or_else(|| "Balance —".into());
    // Cost is the whole run's: every model request it made.
    let cost_label = thread
        .run_usage
        .as_ref()
        .and_then(|u| u.cost)
        .map(|v| format!("Cost {v:.4}"))
        .unwrap_or_else(|| "Cost —".into());
    let tool_count = thread.grant.capabilities.len();
    rsx! {
        Button { class: "a206-context-widget", size: ButtonSize::Sm, variant: ButtonVariant::Ghost, popovertarget: "{details}",
            aria_label: "Context, usage and tool permissions", title: "Context, usage and tool permissions",
            span { class: "a206-context-dot", aria_hidden: "true", style: context.map(|v| format!("background: conic-gradient(currentColor {}%, transparent 0)", v.clamp(0.0, 100.0))) } "{context_label}"
            span { class: "a206-tools-count", "· {tool_count} tools" }
        }
        Button { class: "a206-account-widget", size: ButtonSize::Sm, variant: ButtonVariant::Ghost, popovertarget: "{details}",
            aria_label: "API balance and model costs", title: "API balance and model costs", "{balance_label}" span { "· {cost_label}" }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_counts_shorten_past_a_thousand_and_unknowns_show_a_dash() {
        assert_eq!(short_tokens(None), "—");
        assert_eq!(short_tokens(Some(999)), "999");
        assert_eq!(short_tokens(Some(1000)), "1.0k");
        assert_eq!(short_tokens(Some(12_345)), "12.3k");
    }
}
