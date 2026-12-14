//! The composer's compact context, balance and cost widgets.
use crate::conversation::{Selected, context_used};
use a206_core::{Catalog, Thread};
use fc_dioxus::prelude::*;

/// A token count in thousands past a thousand, or a dash when not reported.
fn short_tokens(value: Option<u64>) -> String {
    match value {
        Some(v) if v >= 1000 => format!("{:.1}k", v as f64 / 1000.0),
        Some(v) => v.to_string(),
        None => "—".into(),
    }
}

/// A catalog's token balance, or else its balance in its currency.
fn balance_label(catalog: Option<&Catalog>) -> String {
    catalog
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
        .unwrap_or_else(|| "Balance —".into())
}

/// Context used and tools granted, then balance and cost; each opens the
/// conversation's details.
#[component]
pub(super) fn UsageWidgets(thread: Thread) -> Element {
    let id = thread.id;
    let mut details = crate::conversation::Details::use_shared().open;
    // The model's context limit and its provider's balance, read when the
    // snapshot changes and rendered again only when they do.
    let (limit, balance_label) = crate::use_thread_with(thread.id, |thread, snapshot| {
        let selected = Selected::of(snapshot, thread);
        (
            selected.model.and_then(|m| m.context_limit),
            balance_label(selected.catalog),
        )
    })()
    .unwrap_or_else(|| (None, balance_label(None)));
    let used = thread.usage.as_ref().and_then(|u| u.input_tokens);
    let context = context_used(used, limit);
    let context_label = format!("{} / {} ctx", short_tokens(used), short_tokens(limit));
    // Cost is the whole run's: every model request it made.
    let cost_label = thread
        .run_usage
        .as_ref()
        .and_then(|u| u.cost)
        .map(|v| format!("Cost {v:.4}"))
        .unwrap_or_else(|| "Cost —".into());
    let tool_count = thread.grant.capabilities.len();
    // The composer's copy has no messages; read the speed from the snapshot.
    let speed = crate::use_thread_with(id, |thread, _| {
        crate::conversation::timing::latest_rate(thread)
    })()
    .flatten()
    .map(crate::conversation::timing::rate);
    rsx! {
        Button { class: "a206-context-widget", size: ButtonSize::Sm, variant: ButtonVariant::Ghost, aria_haspopup: "dialog",
            onclick: move |_| details.set(Some(id)),
            aria_label: "Context, usage and tool permissions", title: "Context, usage and tool permissions",
            if let Some(pct) = context {
                ProgressRing {
                    label: name!("Context used"),
                    percent: Percent::new(pct),
                    size: RingSize::Sm,
                    error: pct >= 85.0,
                }
            }
            "{context_label}"
            span { class: "a206-tools-count", "· {tool_count} tools" }
        }
        Button { class: "a206-account-widget", size: ButtonSize::Sm, variant: ButtonVariant::Ghost, aria_haspopup: "dialog",
            onclick: move |_| details.set(Some(id)),
            aria_label: "API balance and model costs", title: "API balance and model costs", "{balance_label}" span { "· {cost_label}" }
        }
        if let Some(speed) = speed {
            Text { tag: HtmlTag::Span, tone: TextTone::Muted, type_role: TypeRole::BodySmall,
                title: "Output speed of the latest reply that reported its tokens", "{speed}" }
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
