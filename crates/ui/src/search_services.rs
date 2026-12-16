//! The web search services the web extension's `web_search` tool may query, on the
//! Connections page: added and removed through the same settings command as
//! `agent206 search-services`.
use crate::{State, forms::FormDialog};
use a206_core::web_search::{SearchApi, SearchConfig};
use fc_dioxus::prelude::*;

/// The configured search services, each removable.
#[component]
pub(crate) fn SearchServices() -> Element {
    let state = use_context::<State>();
    let services = crate::use_snapshot(|snapshot| snapshot.settings.search_services.clone());
    rsx! {
        if services.read().is_empty() {
            Text { tone: TextTone::Muted, "No search services yet. Add Brave Search, Exa or a SearXNG instance (no key needed) so the web_search tool has somewhere to send a query." }
        }
        for service in services.read().iter() {
            { let id = service.id; rsx! { Card { key: "{id}",
                CardHeader { CardTitle { "{service.label}" } CardSubtitle { "{service.base_url}" } }
                CardBody { Cluster { Badge { "{service.api.label()}" }
                    if service.credential.is_empty() { Badge { "No key" } } else { Badge { "Vault credential: {service.credential}" } } } }
                CardFooter { Button { variant: ButtonVariant::Ghost, onclick: move |_| {
                    state.save_settings(|settings| {
                    settings.search_services.retain(|s| s.id != id);
                    });
                }, Icon { name: IconName::Trash, size: IconSize::Sm } "Remove search service" } }
            } } }
        }
    }
}

/// Adding a search service, in a dialog.
#[component]
pub(crate) fn AddSearchService(onclose: EventHandler<()>) -> Element {
    let state = use_context::<State>();
    let mut api = use_signal(|| None::<String>);
    let mut label = use_signal(String::new);
    let mut endpoint = use_signal(String::new);
    let mut credential = use_signal(String::new);
    let chosen = SearchApi::ALL
        .into_iter()
        .find(|a| Some(a.label()) == api.read().as_deref());
    let ready = chosen.is_some()
        && !label().trim().is_empty()
        && !endpoint().trim().is_empty()
        && (chosen.is_some_and(|a| !a.needs_key()) || !credential().trim().is_empty());
    rsx! { FormDialog { title: "Add a search service", submit: "Save search service", size: DialogSize::Lg, onclose, ready,
        description: "A key stays in the vault; the broker sends it only to the endpoint it is bound to. SearXNG needs none.",
        onsubmit: move |saving| {
            let Some(chosen) = SearchApi::ALL.into_iter().find(|a| Some(a.label()) == api.read().as_deref()) else { return };
            state.save_settings_for(saving, |settings| {
                let mut service = SearchConfig::new(label().trim().to_owned(), chosen, credential().trim().to_owned());
                service.base_url = endpoint().trim().to_owned();
                settings.search_services.push(service);
            });
        },
        GridAuto {
            Field { label: rsx! { "Service" }, Select { label: name!("Search service"), value: ReadSignal::from(api), placeholder: "Choose a service",
                options: SearchApi::ALL.into_iter().map(|a| SelectChoice::new(a.label(), a.label())).collect(),
                onchange: move |value: String| {
                    if let Some(chosen) = SearchApi::ALL.into_iter().find(|a| a.label() == value) {
                        endpoint.set(chosen.default_base_url().to_owned());
                        if label().trim().is_empty() { label.set(chosen.label().to_owned()); }
                    }
                    api.set(Some(value));
                }
            } }
            Field { label: rsx! { "Name" }, hint: rsx! { "The model picks a service by this name." }, Input { value: ReadSignal::from(label), oninput: move |v| label.set(v), placeholder: "A name you recognize" } }
            Field { label: rsx! { "API endpoint" }, hint: rsx! { "HTTPS or loopback HTTP." }, Input { r#type: InputType::Url, value: ReadSignal::from(endpoint), oninput: move |v| endpoint.set(v), placeholder: "The service's API endpoint" } }
            Field { label: rsx! { "Vault credential name" }, hint: rsx! { if chosen.is_some_and(|a| !a.needs_key()) { "Optional for this service. A reference only. Never paste an API key here." } else { "A reference only. Never paste an API key here." } }, Input { value: ReadSignal::from(credential), oninput: move |v| credential.set(v), placeholder: "Saved credential name" } }
        }
        if let Some(chosen) = chosen { Text { tone: TextTone::Muted, "{chosen.setup()}" } }
    } }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn configured_services_are_listed_with_their_endpoint_and_key_name() {
        let word = || Uuid::new_v4().simple().to_string();
        let mut snapshot = crate::empty_snapshot();
        let service = SearchConfig::new(word(), SearchApi::Exa, word());
        snapshot.settings.search_services = vec![service.clone()];
        let html = crate::route::tests::render_page(snapshot, || rsx! { SearchServices {} });
        for shown in [
            service.label.as_str(),
            service.base_url.as_str(),
            service.credential.as_str(),
            SearchApi::Exa.label(),
            "Remove search service",
        ] {
            assert!(html.contains(shown), "{shown} missing");
        }
    }
}
