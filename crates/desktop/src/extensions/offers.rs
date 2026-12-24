//! What a package brings: its tools, triggers and hooks, and where it may
//! connect. The same whether it is installed or waits for a review.
use crate::ui;
use a206_core::extension::HookEvent;
use a206_core::extension::words::short_digest;
use a206_core::words::Tone;
use a206_core::{PluginSource, PluginSummary};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Div, SharedString, div};

/// What sets a hook off.
fn runs(event: HookEvent) -> &'static str {
    match event {
        HookEvent::PreToolUse => "Before a tool runs",
        HookEvent::PostToolUse => "After a tool ran",
        HookEvent::RunStop => "When a reply ends",
    }
}

fn entry(name: &str, says: &str, cx: &App) -> Div {
    div()
        .flex()
        .flex_col()
        .child(
            div()
                .text_sm()
                .font_family(ui::mono(cx))
                .child(SharedString::from(name.to_owned())),
        )
        .child(ui::small(says.to_owned(), cx))
}

/// A card for each kind of thing `plugin` offers.
pub fn cards(plugin: &PluginSummary, cx: &App) -> Vec<AnyElement> {
    let listed = |title: &'static str, entries: Vec<Div>| {
        (!entries.is_empty()).then(|| {
            let entries = div().flex().flex_col().gap_2().children(entries);
            ui::card(title, entries, cx).into_any_element()
        })
    };
    let tools = plugin.tools.iter();
    let tools = tools.map(|tool| entry(&tool.name, &tool.description, cx));
    let triggers = plugin.triggers.iter();
    let triggers = triggers.map(|trigger| entry(&trigger.name, &trigger.description, cx));
    let hooks = plugin.hooks.iter().map(|hook| {
        let only = hook.tool_filter.as_deref().filter(|only| *only != "*");
        let when = match only {
            Some(only) => format!("{} ({only})", runs(hook.event)),
            None => runs(hook.event).to_owned(),
        };
        entry(&hook.name, &format!("{when}: {}", hook.description), cx)
    });
    [
        listed("Tools for agents", tools.collect()),
        listed("Triggers for schedules", triggers.collect()),
        listed("Runs by itself", hooks.collect()),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Which package this is: whose, its version, its digest and its id.
pub fn identity(plugin: &PluginSummary, cx: &App) -> Vec<AnyElement> {
    let mut chips = Vec::new();
    match &plugin.source {
        PluginSource::Bundled => chips.push(ui::chip("Bundled", Tone::Neutral, cx)),
        PluginSource::Installed { digest } => {
            chips.push(ui::chip("Installed by you", Tone::Warning, cx));
            chips.push(package(digest, cx));
        }
    }
    chips.extend(version(plugin, cx));
    chips.push(ui::small(plugin.id.clone(), cx).font_family(ui::mono(cx)));
    chips
        .into_iter()
        .map(IntoElement::into_any_element)
        .collect()
}

/// The start of a package's digest, enough to tell packages apart.
pub fn package(digest: &str, cx: &App) -> Div {
    ui::chip(
        format!("Package {}", short_digest(digest)),
        Tone::Neutral,
        cx,
    )
}

pub fn version(plugin: &PluginSummary, cx: &App) -> Option<Div> {
    let version = &plugin.version;
    (!version.is_empty()).then(|| ui::chip(format!("Version {version}"), Tone::Neutral, cx))
}
