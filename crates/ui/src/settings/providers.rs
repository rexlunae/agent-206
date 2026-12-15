//! The Connections page: model provider connections, the preset library,
//! search services and coding-agent runtimes.
use super::{backends::BackendRuntimes, presets::PresetLibrary};
use crate::{PageFrame, Saving, State, dispatch, forms::PageSection};
use a206_core::{Catalog, Command, ProviderApi, ProviderConfig};
use fc_dioxus::prelude::*;
use uuid::Uuid;

/// What the page's dialog holds.
#[derive(Clone, Copy, PartialEq)]
enum Opened {
    NewProvider,
    Library,
    NewSearch,
}

#[component]
pub(crate) fn ProvidersContent() -> Element {
    // One connection editor is open at a time.
    let mut editing = use_signal(|| None::<Uuid>);
    let mut opened = use_signal(|| None::<Opened>);
    let providers = crate::use_snapshot(|snapshot| snapshot.settings.providers.clone());
    let editing_present = editing().is_some_and(|id| providers.read().iter().any(|p| p.id == id));
    use_effect(move || {
        if let Some(id) = editing()
            && !providers.read().iter().any(|p| p.id == id)
        {
            editing.set(None);
        }
    });
    crate::overlays::DialogBusy::use_guard(opened().is_some() || editing_present);
    let tasks = crate::tasks::Tasks::listener();
    rsx! { Stack {
        PageSection { title: "Model providers", note: "An API endpoint and its vault credential. Its models and reported limits are discovered live.",
            actions: rsx! {
                Button { variant: ButtonVariant::Ghost, aria_haspopup: "dialog", onclick: move |_| crate::tasks::open(tasks, crate::tasks::Task::Import), "Import…" }
                Button { variant: ButtonVariant::Ghost, aria_haspopup: "dialog", onclick: move |_| opened.set(Some(Opened::Library)), "Provider library" }
                Button { id: "add-provider-button", variant: ButtonVariant::Primary, aria_haspopup: "dialog", onclick: move |_| opened.set(Some(Opened::NewProvider)),
                    Icon { name: IconName::Plus, size: IconSize::Sm } "Add provider" }
            },
            if providers.read().is_empty() {
                Text { tone: TextTone::Muted, "No providers yet. Add one to choose its models in a conversation." }
            }
            for provider in providers.read().iter().cloned() {
                ProviderCard { key: "{provider.id}", provider, editing }
            }
        }
        PageSection { title: "Web search", note: "Services the web_search tool sends queries to. A conversation can use one once it has the network grant and permits the tool.",
            actions: rsx! { Button { variant: ButtonVariant::Secondary, aria_haspopup: "dialog", onclick: move |_| opened.set(Some(Opened::NewSearch)),
                Icon { name: IconName::Plus, size: IconSize::Sm } "Add search service" } },
            crate::search_services::SearchServices {}
        }
        PageSection { title: "Coding-agent backends", note: "Optional Codex or Claude Agent runtimes, configured separately from model providers.",
            BackendRuntimes {}
        }
        match opened() {
            Some(Opened::NewProvider) => rsx! { NewConnection { onclose: move |_| opened.set(None) } },
            Some(Opened::Library) => rsx! {
                Dialog { open: true, onclose: move |_| opened.set(None), title: rsx! { "Provider library" }, size: DialogSize::Lg, scrollable: true,
                    description: rsx! { "The presets Add provider offers. Stored overrides never change existing connections." },
                    PresetLibrary {}
                }
            },
            Some(Opened::NewSearch) => rsx! { crate::search_services::AddSearchService { onclose: move |_| opened.set(None) } },
            None => rsx! {},
        }
    } }
}

#[component]
pub(crate) fn Providers() -> Element {
    rsx! { PageFrame { icon: IconName::Link, title: "Connections", description: "The model providers, search services and coding-agent runtimes your agents reach. Keys stay in the vault.",
        ProvidersContent {}
    } }
}

/// The origin a vault credential for `endpoint` is bound to.
fn key_origin(endpoint: &str) -> Option<String> {
    a206_core::providers::base_url(endpoint.trim())
        .ok()
        .map(|url| url.origin().ascii_serialization())
}

/// Adding a connection from a preset or by hand, with a vault credential
/// chosen or added for its origin, in a dialog.
#[component]
fn NewConnection(onclose: EventHandler<()>) -> Element {
    let state = use_context::<State>();
    let mut label = use_signal(String::new);
    let mut endpoint = use_signal(String::new);
    let mut preset = use_signal(|| None::<String>);
    let mut api = use_signal(|| ProviderApi::OpenAi.label().to_owned());
    let api_value = use_memo(move || Some(api()));
    let mut credential = use_signal(|| None::<String>);
    let mut adding_key = use_signal(|| None::<crate::vault::ProviderKey>);
    let adding = adding_key().is_some();
    let edit_availability = Availability::enabled_when(!adding);
    let origin = key_origin(&endpoint());
    let presets = use_snapshot_presets();
    let presets = presets.read();
    let selected = presets
        .iter()
        .find(|p| Some(&p.id) == preset.read().as_ref());
    // The dialog closes once the gateway has taken the connection; one it
    // refuses is shown here, with the fields as they were.
    let saving = Saving::use_new();
    let mut created_id = use_signal(|| None::<Uuid>);
    use_effect(move || {
        if saving.saved() {
            if let Some(provider) = created_id.take() {
                dispatch(state, Command::RefreshCatalog { provider });
            }
            onclose.call(());
        }
    });
    let sending = saving.sending();
    rsx! { Dialog { open: true, onclose: move |()| if !saving.sending() && adding_key.peek().is_none() { onclose.call(()); }, title: rsx! { "Add a provider" }, size: DialogSize::Lg, scrollable: true,
        description: rsx! { "Choose a connector. Its models and account facts come from its API." },
        footer: rsx! {
            Button { variant: ButtonVariant::Ghost, availability: Availability::enabled_when(!(adding || sending)), onclick: move |_| if !saving.sending() && adding_key.peek().is_none() { onclose.call(()); }, "Cancel" }
            Button { variant: ButtonVariant::Primary, availability: Availability::enabled_when(!(adding || sending || label().trim().is_empty() || endpoint().trim().is_empty())), onclick: move |_| {
                let id = Uuid::new_v4();
                created_id.set(Some(id));
                state.save_settings_for(saving, |settings| {
                    settings.providers.push(ProviderConfig { id, label: label().trim().to_owned(), base_url: endpoint().trim().to_owned(), credential: crate::connections::credential_reference(credential()), api: ProviderApi::ALL.into_iter().find(|a| a.label() == api()).unwrap_or_default(), shared: false });
                });
            }, if sending { "Saving…" } else { "Save connection" } }
        },
        Stack {
            if let Some(report) = saving.rejected() {
                crate::error::ErrorNotice { report, title: "Not saved".to_string(), dismiss: move |()| saving.dismiss() }
            }
            GridAuto {
                Field { label: rsx! { "Provider" }, Select { label: name!("Provider connector"), availability: edit_availability.clone(), value: ReadSignal::from(preset), placeholder: "Choose provider",
                    options: presets.iter().map(|p| SelectChoice::new(p.id.clone(), p.name.clone()).in_group(p.group.clone())).collect(),
                    onchange: move |value: String| { if let Some(p) = state.data.read().settings.provider_presets.effective().into_iter().find(|p| p.id == value) { preset.set(Some(value)); label.set(p.name); endpoint.set(p.base_url); api.set(p.api.label().into()); credential.set(None); } }
                } }
                Field { label: rsx! { "Connection name" }, Input { availability: edit_availability.clone(), value: ReadSignal::from(label), oninput: move |v| label.set(v), placeholder: "A name you recognize" } }
                Field { label: rsx! { "API base URL" }, hint: rsx! { "Include the API path, usually /v1. HTTPS or loopback HTTP." }, Input { availability: edit_availability.clone(), r#type: InputType::Url, value: ReadSignal::from(endpoint), oninput: move |v| endpoint.set(v), placeholder: "Your API endpoint" } }
                Field { label: rsx! { "Protocol" }, Select { label: name!("Provider API protocol"), availability: edit_availability.clone(), value: ReadSignal::from(api_value),
                    options: ProviderApi::ALL.into_iter().map(|a| SelectChoice::new(a.label(), a.label())).collect(), onchange: move |value| api.set(value)
                } }
            }
            Text { tone: TextTone::Muted, {selected.map(|p| p.setup.clone()).unwrap_or_else(|| "Choose a provider, or enter a custom connection. The preset library activates no accounts.".into())} }
            Cluster {
                if credential().is_none() {
                    Badge { "No vault credential" }
                } else {
                    Badge { tone: BadgeTone::Success, "Vault credential selected" }
                    Button { size: ButtonSize::Sm, variant: ButtonVariant::Ghost, availability: edit_availability.clone(), onclick: move |_| credential.set(None), "Remove credential selection" }
                }
                Button { size: ButtonSize::Sm, variant: ButtonVariant::Secondary, availability: Availability::enabled_when(!(adding || label().trim().is_empty() || origin.is_none())), onclick: move |_| {
                    if let Some(origin) = key_origin(&endpoint()) {
                        adding_key.set(Some(crate::vault::ProviderKey { label: label().trim().to_owned(), origin }));
                    }
                }, "Choose or add vault credential" }
            }
            if let Some(provider) = adding_key() {
                Text { tone: TextTone::Muted, "Unlock the vault and choose a credential bound to this origin, or select Add API key. A new key is saved separately before the connection; canceling setup does not delete it." }
                crate::vault::VaultSection { provider: Some(provider), onsaved: move |name: String| { credential.set(Some(name)); adding_key.set(None); } }
                Button { variant: ButtonVariant::Ghost, onclick: move |_| adding_key.set(None), "Close vault setup" }
            } else {
                Text { tone: TextTone::Muted, "A credential is bound to the provider's exact origin. Unlock the vault and pair the gateway before use; Security disables a credential or changes where it may be sent." }
            }
        }
    } }
}

/// The provider presets the library currently offers.
fn use_snapshot_presets() -> Memo<Vec<a206_core::ProviderPreset>> {
    crate::use_snapshot(|snapshot| snapshot.settings.provider_presets.effective())
}

/// One connection, its catalog, and editing, refreshing or removing it.
/// `editing` is the connection whose editor is open.
#[component]
fn ProviderCard(provider: ProviderConfig, editing: Signal<Option<Uuid>>) -> Element {
    let state = use_context::<State>();
    let overlays = crate::overlays::Overlays::listener();
    let provider_id = provider.id;
    let snapshot = state.data.read();
    let catalog = snapshot.catalog(provider_id).cloned();
    let has_models = catalog.as_ref().is_some_and(|c| !c.models.is_empty());
    let default_model = snapshot
        .settings
        .default_model
        .as_ref()
        .filter(|key| key.provider == provider_id)
        .map(|key| key.model.clone());
    rsx! { Card {
        CardHeader {
            CardHeading { CardTitle { "{provider.label}" } CardSubtitle { "{provider.base_url}" } }
            Cluster { gap: ClusterGap::S1,
                if default_model.is_some() {
                    Badge { tone: BadgeTone::Accent, "Default" }
                }
                Badge { "{provider.api.label()}" }
                if provider.shared {
                    crate::shared_providers::NotSecured {}
                } else if provider.credential.is_some() {
                    Badge { tone: BadgeTone::Success, "Vault broker" }
                }
            }
        }
        CardBody {
            if provider.shared {
                Text { tone: TextTone::Muted, type_role: Some(TypeRole::BodySmall), {crate::shared_providers::REASON} }
            }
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
            if let Some(catalog) = catalog {
                CatalogDetails { catalog, default_model }
            } else {
                Text { tone: TextTone::Muted, "No catalog fetched yet. Refresh models to discover available models." }
            }
        }
        CardFooter {
            if has_models {
                Button { variant: ButtonVariant::Primary, onclick: move |_| {
                    if !crate::desktop_windows::request_start_chat(provider_id, None) {
                        if let Some(overlays) = overlays {
                            overlays.close_all();
                        }
                        crate::client::start_chat_with_provider(state, provider_id, None);
                    }
                }, Icon { name: IconName::Sparkles, size: IconSize::Sm } "Start chat" }
            }
            // The main profile's providers are changed only there (ENV-017).
            if !provider.shared {
                Button { id: "edit-provider-{provider_id}", variant: ButtonVariant::Secondary, onclick: move |_| editing.set(Some(provider_id)), Icon { name: IconName::Edit, size: IconSize::Sm } "Edit connection" }
            }
            Button { variant: ButtonVariant::Secondary, onclick: move |_| dispatch(state, Command::RefreshCatalog { provider: provider_id }), Icon { name: IconName::Refresh, size: IconSize::Sm } "Refresh models" }
            if !provider.shared {
                Button { variant: ButtonVariant::Ghost, onclick: move |_| state.save_settings(|settings| settings.providers.retain(|p| p.id != provider_id)), Icon { name: IconName::Trash, size: IconSize::Sm } "Remove connection" }
            }
        }
    } }
}

fn format_span(seconds: u64) -> String {
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3_600 {
        format!("{}m", seconds / 60)
    } else if seconds < 86_400 {
        format!("{}h", seconds / 3_600)
    } else {
        format!("{}d", seconds / 86_400)
    }
}

fn format_freshness(fetched_at: u64, expires_at: u64, now: u64) -> String {
    let refreshed = if now >= fetched_at {
        format!("{} ago", format_span(now - fetched_at))
    } else {
        "just now".to_owned()
    };
    if expires_at == u64::MAX {
        format!("Refreshed {refreshed}")
    } else if now >= expires_at {
        format!("Expired {} ago", format_span(now - expires_at))
    } else {
        format!(
            "Refreshed {refreshed} · expires in {}",
            format_span(expires_at - now)
        )
    }
}

fn format_price_per_million(cost: Option<f64>) -> String {
    match cost {
        Some(v) => format!("{:.2} / 1M", v * 1_000_000.0),
        None => "not reported".to_owned(),
    }
}

/// What a provider's API reported: its models, their limits and prices,
/// and the account balance.
#[component]
fn CatalogDetails(catalog: Catalog, default_model: Option<String>) -> Element {
    let now = crate::catalogs::now();
    let freshness = format_freshness(catalog.fetched_at, catalog.expires_at, now);
    let balance = catalog
        .balance
        .map(|v| {
            format!(
                "{v:.2} {}",
                catalog.balance_currency.as_deref().unwrap_or("units")
            )
        })
        .or_else(|| catalog.token_balance.map(|v| format!("{v} tokens")))
        .unwrap_or_else(|| "Not reported by API".to_owned());
    rsx! { Stack { gap: StackGap::S2,
        DescriptionList { divided: true,
            DescriptionItem { term: rsx! { "Catalog" }, "{freshness}" }
            if let Some(model) = &default_model {
                DescriptionItem { term: rsx! { "Default model" }, code { "{model}" } }
            }
            DescriptionItem { term: rsx! { "Account balance" }, "{balance}" }
        }
        Disclosure { summary: rsx! { "{catalog.models.len()} models" },
            List { divided: true, dense: true,
                for model in &catalog.models {
                    ListItem { key: "{model.key.model}",
                        headline: rsx! { "{model.name}" },
                        supporting: rsx! {
                            {format!(
                                "In: {} · Out: {}",
                                format_price_per_million(model.input_cost_per_token),
                                format_price_per_million(model.output_cost_per_token),
                            )}
                        },
                        trailing: rsx! {
                            if let Some(ctx) = model.context_limit {
                                Badge { tone: BadgeTone::Neutral, "{ctx / 1000}k ctx" }
                            }
                        },
                    }
                }
            }
        }
    } }
}

#[cfg(test)]
mod tests {
    use super::{format_freshness, format_price_per_million};

    #[test]
    fn catalog_freshness_and_prices_format_for_humans() {
        assert_eq!(
            format_freshness(1_000, 4_600, 1_300),
            "Refreshed 5m ago · expires in 55m"
        );
        assert_eq!(format_freshness(1_000, 1_600, 2_200), "Expired 10m ago");
        assert_eq!(format_price_per_million(Some(0.000_003)), "3.00 / 1M");
        assert_eq!(format_price_per_million(None), "not reported");
    }
}

#[cfg(test)]
mod shared_tests {
    use super::ProvidersContent;
    use crate::route::tests::Live;
    use dioxus::prelude::*;

    /// ENV-018: a main profile provider is marked, says why, and offers no
    /// edit or removal here; the environment's own provider is unmarked.
    #[test]
    fn main_profile_providers_are_marked_and_kept_as_listed() {
        let mut snapshot = crate::empty_snapshot();
        let own = uuid::Uuid::new_v4();
        let shared = uuid::Uuid::new_v4();
        for (id, label, is_shared) in [(own, "Own", false), (shared, "Main", true)] {
            snapshot.settings.providers.push(a206_core::ProviderConfig {
                id,
                label: label.into(),
                base_url: "https://api.example.com/v1".into(),
                credential: Some("key".into()),
                api: Default::default(),
                shared: is_shared,
            });
        }
        let page = Live::page(snapshot, || rsx! { ProvidersContent {} });
        let html = page.html();
        assert_eq!(
            html.matches(crate::shared_providers::LABEL).count(),
            1,
            "{html}"
        );
        assert!(html.contains(crate::shared_providers::REASON));
        assert!(html.contains(&format!("edit-provider-{own}")));
        assert!(!html.contains(&format!("edit-provider-{shared}")));
    }
}
