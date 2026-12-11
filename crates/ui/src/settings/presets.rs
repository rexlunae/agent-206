//! The provider preset library: bundled presets and the user's overrides.
use crate::{Saving, State};
use a206_core::{ProviderApi, ProviderPreset};
use fc_dioxus::prelude::*;
use uuid::Uuid;

/// Bundled and custom provider presets, each editable, hideable or
/// restorable.
#[component]
pub(super) fn PresetLibrary() -> Element {
    let state = use_context::<State>();
    let mut selected = use_signal(|| None::<String>);
    let mut editing = use_signal(|| false);
    let mut generation = use_signal(|| 0_u64);
    // The library is in a dialog, which covers the shell's notices: what the
    // gateway refuses is shown here, and the editor keeps its draft.
    let saving = Saving::use_new();
    let library_memo = crate::use_snapshot(|snapshot| snapshot.settings.provider_presets.clone());
    let builtins = use_memo(move || CheckState::from(library_memo.read().include_builtins));
    let library = library_memo.read();
    let entries = library.all();
    let initial = entries
        .iter()
        .find(|p| Some(&p.id) == selected.read().as_ref())
        .cloned();
    // Reload form values after a saved override is restored or changed elsewhere.
    let editor_key = format!("{:?}:{initial:?}:{}", selected(), generation());
    let options = entries
        .iter()
        .map(|p| {
            SelectChoice::new(
                p.id.clone(),
                if library.disabled.contains(&p.id) {
                    format!("{} · hidden", p.name)
                } else {
                    p.name.clone()
                },
            )
            .in_group(p.group.clone())
        })
        .collect();
    rsx! { Stack {
            if let Some(report) = saving.rejected() {
                crate::error::ErrorNotice { report, title: "Not saved".to_string(), dismiss: move |()| saving.dismiss() }
            }
            Text { tone: TextTone::Muted, "{library.effective().len()} visible presets" }
            Checkbox { label: rsx! { "Include bundled providers" }, checked: ReadSignal::from(builtins), onchange: move |include| { state.save_settings_for(saving, |settings| { settings.provider_presets.include_builtins = include; }); } }
            Cluster {
                Select { label: name!("Edit provider preset"), value: ReadSignal::from(selected), options, placeholder: "Choose a preset to edit", onchange: move |value| { selected.set(Some(value)); editing.set(true); } }
                Button { variant: ButtonVariant::Secondary, onclick: move |_| { selected.set(None); generation.set(generation().wrapping_add(1)); editing.set(true); }, "New preset" }
            }
            if editing() { PresetEditor { key: "{editor_key}", initial, saving } }
    } }
}
#[component]
fn PresetEditor(initial: Option<ProviderPreset>, saving: Saving) -> Element {
    let state = use_context::<State>();
    let new_id = Uuid::new_v4().to_string();
    let original = initial.as_ref().map(|p| p.id.clone());
    let is_builtin = original
        .as_ref()
        .is_some_and(|id| ProviderPreset::builtins().iter().any(|p| &p.id == id));
    let hidden = original.as_ref().is_some_and(|id| {
        state
            .data
            .read()
            .settings
            .provider_presets
            .disabled
            .contains(id)
    });
    let mut id = use_signal(|| initial.as_ref().map(|p| p.id.clone()).unwrap_or(new_id));
    let mut name = use_signal(|| initial.as_ref().map(|p| p.name.clone()).unwrap_or_default());
    let mut group = use_signal(|| {
        initial
            .as_ref()
            .map(|p| p.group.clone())
            .unwrap_or_else(|| "Custom".into())
    });
    let mut url = use_signal(|| {
        initial
            .as_ref()
            .map(|p| p.base_url.clone())
            .unwrap_or_default()
    });
    let mut setup = use_signal(|| {
        initial
            .as_ref()
            .map(|p| p.setup.clone())
            .unwrap_or_default()
    });
    let mut api = use_signal(|| {
        initial
            .as_ref()
            .map(|p| p.api)
            .unwrap_or_default()
            .label()
            .to_owned()
    });
    let api_value = use_memo(move || Some(api()));
    let reset_id = original.clone();
    let hide_id = original.clone();
    rsx! { Stack {
        Divider {}
        GridAuto {
            Field { label: rsx! { "Preset ID" }, hint: rsx! { "Stable letters, digits, dots, hyphens or underscores. Reuse a bundled ID to override it." }, Input { value: ReadSignal::from(id), oninput: move |v| id.set(v), placeholder: "Stable identifier" } }
            Field { label: rsx! { "Provider name" }, Input { value: ReadSignal::from(name), oninput: move |v| name.set(v) } }
            Field { label: rsx! { "Group" }, Input { value: ReadSignal::from(group), oninput: move |v| group.set(v) } }
            Field { label: rsx! { "API base URL" }, hint: rsx! { "Leave blank to require a per-account endpoint. No credentials or query parameters." }, Input { r#type: InputType::Url, value: ReadSignal::from(url), oninput: move |v| url.set(v) } }
            Field { label: rsx! { "Protocol" }, Select { label: name!("Preset API protocol"), value: ReadSignal::from(api_value), options: ProviderApi::ALL.into_iter().map(|a| SelectChoice::new(a.label(), a.label())).collect(), onchange: move |v| api.set(v) } }
        }
        Field { label: rsx! { "Setup instructions · no secrets" }, Textarea { rows: "2", value: ReadSignal::from(setup), oninput: move |v| setup.set(v) } }
        Cluster {
            Button { variant: ButtonVariant::Primary, availability: Availability::enabled_when(!saving.sending()), onclick: move |_| {
                state.save_settings_for(saving, |settings| {
                let entry = ProviderPreset { id: id().trim().to_owned(), name: name().trim().to_owned(), group: group().trim().to_owned(), api: ProviderApi::ALL.into_iter().find(|a| a.label() == api()).unwrap_or_default(), base_url: url().trim().to_owned(), setup: setup() };
                settings.provider_presets.entries.retain(|p| p.id != entry.id);
                settings.provider_presets.disabled.remove(&entry.id);
                settings.provider_presets.entries.push(entry);
                });
            }, "Save preset" }
            if let Some(target) = hide_id { Button { variant: ButtonVariant::Ghost, onclick: move |_| { state.save_settings_for(saving, |settings| { if hidden { settings.provider_presets.disabled.remove(&target); } else { settings.provider_presets.disabled.insert(target.clone()); } }); }, if hidden { "Show preset" } else { "Hide preset" } } }
            if let Some(target) = reset_id { Button { variant: ButtonVariant::Ghost, onclick: move |_| { state.save_settings_for(saving, |settings| { settings.provider_presets.entries.retain(|p| p.id != target); settings.provider_presets.disabled.remove(&target); }); }, if is_builtin { "Restore bundled version" } else { "Delete custom preset" } } }
        }
    } }
}
