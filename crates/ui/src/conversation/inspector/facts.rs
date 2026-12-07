//! A conversation's usage, cost and balance as providers report them.
use crate::{State, conversation::Selected};
use a206_core::{Tally, Thread, UsageTotal};
use fc_dioxus::prelude::*;

/// What the conversation, its last request and its run used and cost.
#[component]
pub(in crate::conversation) fn ThreadFacts(thread: Thread) -> Element {
    let state = use_context::<State>();
    let snapshot = state.data.read();
    let selected = Selected::of(&snapshot, &thread);
    let (model, catalog) = (selected.model, selected.catalog);
    let limit = model.and_then(|m| m.context_limit);
    let input = thread.usage.as_ref().and_then(|u| u.input_tokens);
    let output = thread.usage.as_ref().and_then(|u| u.output_tokens);
    let run = thread.run_usage.as_ref();
    let (run_input, run_output) = (
        run.and_then(|u| u.input_tokens),
        run.and_then(|u| u.output_tokens),
    );
    let cost = run.and_then(|u| u.cost);
    let pct = selected.context_used(&thread);
    let price = |v: Option<f64>| {
        v.map(|v| format!("{:.4} / 1M", v * 1_000_000.0))
            .unwrap_or_else(|| "Not reported".into())
    };
    let number = |v: Option<u64>| {
        v.map(|v| v.to_string())
            .unwrap_or_else(|| "Not reported".into())
    };
    let total = &thread.usage_total;
    let family = UsageTotal::with_subagents(&snapshot.threads, thread.id);
    let has_subagents = snapshot.threads.iter().any(|t| t.parent == Some(thread.id));
    rsx! { div { class: "a206-thread-facts",
        dl { class: "a206-fact-grid",
            dt { "Agent engine" } dd { "{thread.backend.label()}" }
            if let Some(profile) = &thread.profile { dt { "Agent profile" } dd { "{profile.name}" } }
            if let Some(team) = &thread.team { dt { "Agent team" } dd { {match team.role {
                a206_core::TeamRole::Coordinator => format!("{}, coordinating", team.name),
                a206_core::TeamRole::Member => format!("{}, member", team.name),
            }} } }
            if let Some(activity) = &thread.backend_activity { dt { "Last operation" } dd { "{activity}" } }
            dt { "Context used" } dd { {pct.map(|p| format!("{p:.1}%")).unwrap_or_else(|| "Not reported".into())} }
            dt { "Context limit" } dd { "{number(limit)}" }
            dt { "Output limit" } dd { "{number(model.and_then(|m| m.output_limit))}" }
            dt { "Last request input / output" } dd { "{number(input)} / {number(output)}" }
            dt { "Run input / output" } dd { "{number(run_input)} / {number(run_output)}" }
            dt { "Run cost" } dd { {cost.map(|c| format!("{c:.6}")).unwrap_or_else(|| "Not reported".into())} }
            dt { "Conversation input / output" } dd { "{tokens_label(total, &total.input_tokens)} / {tokens_label(total, &total.output_tokens)}" }
            dt { "Conversation cost" } dd { "{costs_label(total, &snapshot.settings.providers)}" }
            if has_subagents {
                dt { "With subagents input / output" } dd { "{tokens_label(&family, &family.input_tokens)} / {tokens_label(&family, &family.output_tokens)}" }
                dt { "With subagents cost" } dd { "{costs_label(&family, &snapshot.settings.providers)}" }
            }
            dt { "Input / output rate" } dd { "{price(model.and_then(|m| m.input_cost_per_token))} / {price(model.and_then(|m| m.output_cost_per_token))}" }
            dt { "Account balance" } dd { {catalog.and_then(|c| c.balance.map(|v| format!("{v:.4} {}", c.balance_currency.as_deref().unwrap_or("provider units")))).unwrap_or_else(|| "Not reported".into())} }
            dt { "Token balance" } dd { "{number(catalog.and_then(|c| c.token_balance))}" }
            dt { "Reasoning effort" } dd { {thread.effort.clone().unwrap_or_else(|| "Provider default".into())} }
            dt { "Subagent models" } dd { "{thread.subagent_models.len()} allowed" }
        }
        if let Some(percent) = pct { Progress { label: name!("Context window used"), value: ProgressValue::Of { value: percent.min(100.0), max: 100.0 } } }
        p { class: "a206-fact-note", "Last response · provider-reported usage" }
        p { class: "a206-fact-note", {totals_note(if has_subagents { &family } else { total })} }
        div { class: "a206-permissions",
            strong { "Tool permissions" }
            if thread.grant.capabilities.is_empty() { Text { tag: HtmlTag::Span, tone: TextTone::Muted, "None granted" } }
            for grant in &thread.grant.capabilities { Badge { "{grant:?}" } }
        }
    } }
}

/// A summed token count, marked as a lower bound unless it is the whole of
/// what was used.
fn tokens_label(total: &UsageTotal, tally: &Tally<u64>) -> String {
    match total.exact(tally) {
        Some(sum) => sum.to_string(),
        None if tally.unreported > 0 => {
            format!("At least {} ({} unreported)", tally.sum, tally.unreported)
        }
        None => format!("At least {}", tally.sum),
    }
}
/// Each provider's summed cost, in its own units, named by its connection.
fn costs_label(total: &UsageTotal, providers: &[a206_core::ProviderConfig]) -> String {
    if total.costs.is_empty() {
        return "Not reported".into();
    }
    total
        .costs
        .iter()
        .map(|cost| {
            let tally = &cost.cost;
            let value = match total.exact(tally) {
                Some(sum) => format!("{sum:.6}"),
                None if tally.unreported > 0 => {
                    format!(
                        "at least {:.6} ({} unreported)",
                        tally.sum, tally.unreported
                    )
                }
                None => format!("at least {:.6}", tally.sum),
            };
            let name = providers
                .iter()
                .find(|p| p.id == cost.provider)
                .map(|p| p.label.as_str())
                .unwrap_or("Removed connection");
            format!("{name}: {value}")
        })
        .collect::<Vec<_>>()
        .join("; ")
}
/// What the conversation totals count, and what they leave out.
fn totals_note(total: &UsageTotal) -> String {
    let mut note = format!(
        "Conversation totals · {} provider usage reports",
        total.reports
    );
    if total.incomplete > 0 {
        note.push_str(&format!(
            ", {} requests reached a provider but ended before a finished response and reported nothing",
            total.incomplete
        ));
    }
    if !total.from_start {
        note.push_str(", requests made before totals were kept are not counted");
    }
    note
}
