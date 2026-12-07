//! The Connections page: model provider connections, the preset library,
//! search services and coding-agent runtimes.
use super::{backends::BackendRuntimes, presets::PresetLibrary};
use crate::{PageFrame, State, dispatch, route::Route};
use a206_core::{Catalog, Command, ProviderApi, ProviderConfig};
use fc_dioxus::prelude::*;
use uuid::Uuid;

#[component]
pub(crate) fn Providers() -> Element {
    let state = use_context::<State>();
    // One connection editor is open at a time.
    let editing = use_signal(|| None::<Uuid>);
    let providers = state.data.read().settings.providers.clone();
    rsx! { PageFrame { icon: IconName::Link, kicker: "Settings", title: "Connections", description: "Connect an API endpoint. Its available models and reported limits are discovered live.", settings_child: true,
        NewConnection {}
        for provider in providers {
            ProviderCard { key: "{provider.id}", provider, editing }
        }
        PresetLibrary {}
        crate::search_services::SearchServices {}
        BackendRuntimes {}
        Alert { title: rsx! { "Credentialed providers" },
            p { "Choose or add a vault credential for the provider's exact origin. Unlock the vault and pair the gateway before use. You can disable the credential or change its permitted destinations in Security. Agent-use policies do not govern requests made by a configured provider." }
            LinkButton { href: Route::Security {}.to_string(), variant: ButtonVariant::Secondary, "Open Security" Icon { name: IconName::ArrowEnd, size: IconSize::Sm } }
        }
    } }
}

/// The origin a vault credential for `endpoint` is bound to.
fn key_origin(endpoint: &str) -> Option<String> {
    a206_core::providers::base_url(endpoint.trim())
        .ok()
        .map(|url| url.origin().ascii_serialization())
}

/// Adding a connection from a preset or by hand, with a vault credential
/// chosen or added for its origin.
#[component]
fn NewConnection() -> Element {
    let state = use_context::<State>();
    let mut label = use_signal(String::new);
    let mut endpoint = use_signal(String::new);
    let mut preset = use_signal(|| None::<String>);
    let mut api = use_signal(|| ProviderApi::OpenAi.label().to_owned());
    let api_value = use_memo(move || Some(api()));
    let mut credential = use_signal(|| None::<String>);
    let mut adding_key = use_signal(|| None::<crate::vault::ProviderKey>);
    let adding = adding_key().is_some();
    let edit_availability = if adding {
        Availability::Disabled
    } else {
        Availability::Enabled
    };
    let origin = key_origin(&endpoint());
    let presets = state.data.read().settings.provider_presets.effective();
    let selected = presets
        .iter()
        .find(|p| Some(&p.id) == preset.read().as_ref());
    rsx! {
        Card { CardHeader { CardTitle { "Add a provider" } CardSubtitle { "Choose a connector. Models and account facts come from its API." } }
            CardBody { GridAuto {
                Field { label: rsx! { "Provider" }, Select { label: name!("Provider connector"), availability: edit_availability.clone(), value: ReadSignal::from(preset), placeholder: "Choose provider",
                    options: presets.iter().map(|p| SelectChoice::new(p.id.clone(), p.name.clone()).in_group(p.group.clone())).collect(),
                    onchange: move |value: String| { if let Some(p) = state.data.read().settings.provider_presets.effective().into_iter().find(|p| p.id == value) { preset.set(Some(value)); label.set(p.name); endpoint.set(p.base_url); api.set(p.api.label().into()); credential.set(None); } }
                } }
                Field { label: rsx! { "Connection name" }, Input { availability: edit_availability.clone(), value: ReadSignal::from(label), oninput: move |v| label.set(v), placeholder: "A name you recognize" } }
                Field { label: rsx! { "API base URL" }, hint: rsx! { "Include the API path, usually /v1. HTTPS or loopback HTTP." }, Input { availability: edit_availability.clone(), r#type: InputType::Url, value: ReadSignal::from(endpoint), oninput: move |v| endpoint.set(v), placeholder: "Your API endpoint" } }
                Field { label: rsx! { "Protocol" }, Select { label: name!("Provider API protocol"), availability: edit_availability.clone(), value: ReadSignal::from(api_value),
                    options: ProviderApi::ALL.into_iter().map(|a| SelectChoice::new(a.label(), a.label())).collect(), onchange: move |value| api.set(value)
                } }
            } }
            CardBody { Text { tone: TextTone::Muted, {selected.map(|p| p.setup.clone()).unwrap_or_else(|| "Select a provider, or enter a custom connection below. No accounts are activated by the preset library.".into())} } }
            CardBody {
                if credential().is_none() {
                    p { "No vault credential selected." }
                } else {
                    p { "Vault credential selected." }
                    Button { variant: ButtonVariant::Ghost, availability: edit_availability.clone(), onclick: move |_| credential.set(None), "Remove credential selection" }
                }
            }
            CardFooter {
                Button { variant: ButtonVariant::Secondary, availability: if adding || label().trim().is_empty() || origin.is_none() { Availability::Disabled } else { Availability::Enabled }, onclick: move |_| {
                    if let Some(origin) = key_origin(&endpoint()) {
                        adding_key.set(Some(crate::vault::ProviderKey { label: label().trim().to_owned(), origin }));
                    }
                }, "Choose or add vault credential" }
                Button { variant: ButtonVariant::Primary, availability: if adding || label().trim().is_empty() || endpoint().trim().is_empty() { Availability::Disabled } else { Availability::Enabled }, onclick: move |_| {
                    state.save_settings(|settings| {
                        settings.providers.push(ProviderConfig { id: Uuid::new_v4(), label: label().trim().to_owned(), base_url: endpoint().trim().to_owned(), credential: crate::connections::credential_reference(credential()), api: ProviderApi::ALL.into_iter().find(|a| a.label() == api()).unwrap_or_default() });
                    });
                }, "Save connection" }
            }
        }
        if let Some(provider) = adding_key() {
            p { "Unlock the vault and choose a credential bound to this origin, or select Add API key. A new key is saved separately before the connection; canceling setup does not delete it." }
            crate::vault::VaultSection { provider: Some(provider), onsaved: move |name: String| { credential.set(Some(name)); adding_key.set(None); } }
            Button { variant: ButtonVariant::Ghost, onclick: move |_| adding_key.set(None), "Close vault setup" }
        }
    }
}

/// One connection, its catalog, and editing, refreshing or removing it.
/// `editing` is the connection whose editor is open.
#[component]
fn ProviderCard(provider: ProviderConfig, editing: Signal<Option<Uuid>>) -> Element {
    let state = use_context::<State>();
    let provider_id = provider.id;
    let snapshot = state.data.read();
    let catalog = snapshot.catalog(provider_id).cloned();
    rsx! { Card {
        CardHeader { CardTitle { "{provider.label}" } CardSubtitle { "{provider.base_url}" } }
        CardBody {
            if editing() == Some(provider_id) {
                div {
                    onkeydown: move |event: KeyboardEvent| {
                        if crate::palette::opens(&event) {
                            event.prevent_default();
                            event.stop_propagation();
                        }
                    },
                    crate::connections::ConnectionEditor { key: "{provider_id}:{state.gateway_generation}", initial: snapshot.settings.clone(), provider: provider_id, onclose: move |_| editing.set(None) }
                }
            }
            Cluster { Badge { "{provider.api.label()}" } if provider.credential.is_some() { Badge { "Vault broker required" } } }
            if let Some(catalog) = catalog {
                CatalogDetails { catalog }
            } else {
                Text { tone: TextTone::Muted, "No catalog fetched yet." }
            }
        }
        CardFooter {
            Button { variant: ButtonVariant::Secondary, onclick: move |_| editing.set(Some(provider_id)), Icon { name: IconName::Edit, size: IconSize::Sm } "Edit connection" }
            Button { variant: ButtonVariant::Secondary, onclick: move |_| dispatch(state, Command::RefreshCatalog { provider: provider_id }), Icon { name: IconName::Refresh, size: IconSize::Sm } "Refresh models" }
            Button { variant: ButtonVariant::Ghost, onclick: move |_| state.save_settings(|settings| settings.providers.retain(|p| p.id != provider_id)), Icon { name: IconName::Trash, size: IconSize::Sm } "Remove connection" }
        }
    } }
}

/// What a provider's API reported: its models, their limits and prices,
/// and the account balance.
#[component]
fn CatalogDetails(catalog: Catalog) -> Element {
    let per_token = |cost: Option<f64>| {
        cost.map(|v| format!("{v} / token"))
            .unwrap_or_else(|| "not reported".into())
    };
    rsx! {
        Cluster { Badge { "{catalog.models.len()} models" } Text { tag: HtmlTag::Span, tone: TextTone::Muted, "Last refreshed: {catalog.fetched_at} · expires: {catalog.expires_at}" } }
        for model in &catalog.models {
            Cluster { justify: ClusterJustify::Between, span { "{model.name}" } Text { tag: HtmlTag::Span, tone: TextTone::Muted, mono: true, {model.context_limit.map(|v| format!("{v} context")).unwrap_or_else(|| "Context not reported".into())} } }
            Text { tone: TextTone::Muted, mono: true, {format!("Input: {} · Output: {}", per_token(model.input_cost_per_token), per_token(model.output_cost_per_token))} }
        }
        Text { tone: TextTone::Muted, "Account balance: {catalog.balance.map(|v| v.to_string()).unwrap_or_else(|| \"not reported by this API\".into())}" }
    }
}
