//! What a conversation runs on, used and cost, as providers report it. Only
//! what was reported is listed; what was not is named in one line.
use crate::{
    conversation::{Selected, context_used},
    use_thread_with,
};
use a206_core::{ModelInfo, Snapshot, Tally, Thread, UsageTotal};
use fc_dioxus::prelude::*;

/// The facts of one section: those reported, and the names of those that
/// were not.
#[derive(Default)]
struct Facts {
    reported: Vec<(&'static str, String)>,
    missing: Vec<&'static str>,
}
impl Facts {
    fn add(&mut self, term: &'static str, value: Option<String>) {
        match value {
            Some(value) => self.reported.push((term, value)),
            None => self.missing.push(term),
        }
    }
    /// The reported facts as a list, then one line naming the rest.
    fn list(&self) -> Element {
        let missing = self
            .missing
            .iter()
            .map(|term| term.to_lowercase())
            .collect::<Vec<_>>()
            .join(", ");
        rsx! {
            if !self.reported.is_empty() {
                DescriptionList { layout: DlLayout::Compact,
                    for (term, value) in &self.reported {
                        DescriptionItem { key: "{term}", term: rsx! { "{term}" }, numeric: true, "{value}" }
                    }
                }
            }
            if !missing.is_empty() { Text { tone: TextTone::Muted, type_role: Some(TypeRole::BodySmall), "Not reported: {missing}." } }
        }
    }
}

/// A count with its thousands grouped.
fn grouped(count: u64) -> String {
    let digits = count.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// Input and output token counts, as far as either was reported.
fn in_out(input: Option<u64>, output: Option<u64>) -> Option<String> {
    let parts: Vec<_> = [(input, "in"), (output, "out")]
        .into_iter()
        .filter_map(|(count, side)| count.map(|count| format!("{} {side}", grouped(count))))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// What the conversation runs on, shown above the sections: its model and
/// who it works as, with how full its context window is.
#[component]
pub(super) fn Overview(thread: Thread) -> Element {
    let model = use_thread_with(thread.id, |thread, snapshot| {
        Selected::of(snapshot, thread)
            .model
            .map(|model| (model.name.clone(), model.context_limit))
    })()
    .flatten();
    let used = context_used(
        thread.usage.as_ref().and_then(|u| u.input_tokens),
        model.as_ref().and_then(|(_, limit)| *limit),
    );
    let team = thread.team.as_ref().map(|team| match team.role {
        a206_core::TeamRole::Coordinator => format!("{}, coordinating", team.name),
        a206_core::TeamRole::Member => format!("{}, member", team.name),
    });
    rsx! { Stack { gap: StackGap::S2,
        DescriptionList { layout: DlLayout::Compact,
            DescriptionItem { term: rsx! { "Model" },
                match &model {
                    Some((name, _)) => rsx! { "{name}" },
                    None => rsx! { Text { tag: HtmlTag::Span, tone: TextTone::Muted, "Not chosen" } },
                }
            }
            if let Some(effort) = &thread.effort { DescriptionItem { term: rsx! { "Reasoning effort" }, "{effort}" } }
            if let Some(profile) = &thread.profile { DescriptionItem { term: rsx! { "Agent profile" }, "{profile.name}" } }
            if let Some(team) = team { DescriptionItem { term: rsx! { "Agent team" }, "{team}" } }
            if let Some(activity) = &thread.backend_activity { DescriptionItem { term: rsx! { "Last operation" }, "{activity}" } }
        }
        if let Some(percent) = used {
            Progress { label: name!("Context window used"), value: ProgressValue::Of { value: percent.min(100.0), max: 100.0 } }
            Text { tone: TextTone::Muted, type_role: Some(TypeRole::BodySmall), {format!("{percent:.1}% of the context window used")} }
        }
    } }
}

/// How much of the model's context window the last request took, and the
/// limits its provider lists.
#[component]
pub(super) fn ContextWindow(thread: Thread) -> Element {
    let limits = use_thread_with(thread.id, |thread, snapshot| {
        Selected::of(snapshot, thread)
            .model
            .map(|model| (model.context_limit, model.output_limit))
    })()
    .flatten();
    let (limit, output) = limits.unwrap_or_default();
    let input = thread.usage.as_ref().and_then(|u| u.input_tokens);
    let mut facts = Facts::default();
    facts.add(
        "Context used",
        context_used(input, limit).map(|percent| format!("{percent:.1}%")),
    );
    facts.add("Context limit", limit.map(grouped));
    facts.add("Output limit", output.map(grouped));
    facts.list()
}

/// What the usage section reads beyond the conversation itself. Read when the
/// snapshot changes; the section renders again only when one of these does.
#[derive(PartialEq)]
struct Listed {
    /// The conversation's model as its provider's catalog lists it.
    model: Option<ModelInfo>,
    /// The provider's account balance in its own units.
    balance: Option<String>,
    token_balance: Option<u64>,
    /// The conversation's cost by connection.
    costs: Option<String>,
    /// Its usage and cost with its subagents', when it has any.
    family: Option<(UsageTotal, Option<String>)>,
}

fn listed(thread: &Thread, snapshot: &Snapshot) -> Listed {
    let selected = Selected::of(snapshot, thread);
    let providers = &snapshot.settings.providers;
    let has_subagents = snapshot.threads.iter().any(|t| t.parent == Some(thread.id));
    Listed {
        model: selected.model.cloned(),
        balance: selected.catalog.and_then(|c| {
            c.balance.map(|v| {
                format!(
                    "{v:.4} {}",
                    c.balance_currency.as_deref().unwrap_or("provider units")
                )
            })
        }),
        token_balance: selected.catalog.and_then(|c| c.token_balance),
        costs: costs_label(&thread.usage_total, providers),
        family: has_subagents.then(|| {
            let family = UsageTotal::with_subagents(&snapshot.threads, thread.id);
            let costs = costs_label(&family, providers);
            (family, costs)
        }),
    }
}

/// What the conversation, its last request and its run used and cost.
#[component]
pub(super) fn Usage(thread: Thread) -> Element {
    let listed = use_thread_with(thread.id, listed);
    let listed = listed.read();
    let Some(Listed {
        model,
        balance,
        token_balance,
        costs,
        family,
    }) = &*listed
    else {
        return rsx! {};
    };
    let model = model.as_ref();
    let last = thread.usage.as_ref();
    let run = thread.run_usage.as_ref();
    let rate = |per_token: Option<f64>| per_token.map(|v| format!("{:.4} / 1M", v * 1_000_000.0));
    let summed = |total: &UsageTotal| {
        (total.reports > 0).then(|| {
            format!(
                "{} in · {} out",
                tokens_label(total, &total.input_tokens),
                tokens_label(total, &total.output_tokens)
            )
        })
    };
    let total = &thread.usage_total;
    let mut facts = Facts::default();
    facts.add(
        "Last request",
        in_out(
            last.and_then(|u| u.input_tokens),
            last.and_then(|u| u.output_tokens),
        ),
    );
    facts.add(
        "This run",
        in_out(
            run.and_then(|u| u.input_tokens),
            run.and_then(|u| u.output_tokens),
        ),
    );
    facts.add(
        "Run cost",
        run.and_then(|u| u.cost).map(|cost| format!("{cost:.6}")),
    );
    facts.add("Conversation", summed(total));
    facts.add("Conversation cost", costs.clone());
    if let Some((family, family_costs)) = family {
        facts.add("With subagents", summed(family));
        facts.add("Cost with subagents", family_costs.clone());
    }
    facts.add(
        "Input rate",
        rate(model.and_then(|m| m.input_cost_per_token)),
    );
    facts.add(
        "Output rate",
        rate(model.and_then(|m| m.output_cost_per_token)),
    );
    facts.add("Account balance", balance.clone());
    facts.add("Token balance", token_balance.map(grouped));
    if facts.reported.is_empty() {
        return rsx! { Text { tone: TextTone::Muted, "Nothing reported yet. Usage and cost appear here as the provider reports them." } };
    }
    rsx! {
        {facts.list()}
        Text { tone: TextTone::Muted, type_role: Some(TypeRole::BodySmall), {totals_note(family.as_ref().map_or(total, |(family, _)| family))} }
    }
}

/// A summed token count, marked as a lower bound unless it is the whole of
/// what was used.
fn tokens_label(total: &UsageTotal, tally: &Tally<u64>) -> String {
    match total.exact(tally) {
        Some(sum) => grouped(sum),
        None if tally.unreported > 0 => {
            format!(
                "at least {} ({} unreported)",
                grouped(tally.sum),
                tally.unreported
            )
        }
        None => format!("at least {}", grouped(tally.sum)),
    }
}
/// Each provider's summed cost, in its own units, named by its connection.
fn costs_label(total: &UsageTotal, providers: &[a206_core::ProviderConfig]) -> Option<String> {
    if total.costs.is_empty() {
        return None;
    }
    let costs = total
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
                .map_or_else(
                    || "Removed connection".to_owned(),
                    |p| crate::shared_providers::named(p, p.label.clone()),
                );
            format!("{name}: {value}")
        })
        .collect::<Vec<_>>()
        .join("; ");
    Some(costs)
}
/// What the conversation totals count, and what they leave out.
fn totals_note(total: &UsageTotal) -> String {
    let mut note = format!("Totals from {} provider usage reports", total.reports);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_are_grouped_by_thousands() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1_000), "1,000");
        assert_eq!(grouped(12_345_678), "12,345,678");
    }

    #[test]
    fn token_counts_name_only_the_sides_that_were_reported() {
        assert_eq!(in_out(None, None), None);
        assert_eq!(in_out(Some(1_200), None).as_deref(), Some("1,200 in"));
        assert_eq!(
            in_out(Some(1_200), Some(34)).as_deref(),
            Some("1,200 in · 34 out")
        );
    }

    #[test]
    fn facts_that_were_not_reported_are_named_once_not_listed() {
        let mut facts = Facts::default();
        facts.add("Run cost", None);
        facts.add("Last request", in_out(Some(5), Some(7)));
        facts.add("Token balance", None);
        let html = dioxus_ssr::render_element(facts.list());
        assert!(html.contains("5 in · 7 out"), "{html}");
        assert!(
            html.contains("Not reported: run cost, token balance."),
            "{html}"
        );
        assert_eq!(html.matches("<dt").count(), 1, "{html}");
    }
}
