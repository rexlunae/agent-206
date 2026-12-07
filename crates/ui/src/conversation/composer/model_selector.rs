//! Choosing a model stays in chat; setup is an explicit choice in the list.
use crate::{State, dispatch, route::Route};
use a206_core::{Command, ModelKey, Snapshot};
use fc_dioxus::prelude::*;
use uuid::Uuid;

fn value(key: &ModelKey) -> String {
    format!("{}:{}", key.provider, key.model)
}

fn connection_origin(provider: &a206_core::ProviderConfig) -> Option<String> {
    a206_core::providers::base_url(&provider.base_url)
        .ok()
        .map(|url| url.origin().ascii_serialization())
}

fn refresh_actions(snapshot: &Snapshot) -> Vec<(Uuid, String)> {
    snapshot
        .settings
        .providers
        .iter()
        .map(|provider| {
            let duplicates: Vec<_> = snapshot
                .settings
                .providers
                .iter()
                .filter(|other| other.label == provider.label)
                .collect();
            let label = if duplicates.len() == 1 {
                format!("Refresh {} models", provider.label)
            } else {
                let origin = connection_origin(provider);
                let same_origin = origin.as_ref().is_some_and(|origin| {
                    duplicates
                        .iter()
                        .filter(|other| connection_origin(other) == Some(origin.clone()))
                        .count()
                        > 1
                });
                let suffix = match origin {
                    Some(origin) if !same_origin => origin,
                    _ => format!(
                        "connection {}",
                        provider
                            .id
                            .simple()
                            .to_string()
                            .chars()
                            .take(8)
                            .collect::<String>()
                    ),
                };
                format!("Refresh {} models ({suffix})", provider.label)
            };
            (provider.id, label)
        })
        .collect()
}

fn choices(snapshot: &Snapshot, selected: Option<&ModelKey>) -> Vec<SelectChoice> {
    let mut choices: Vec<_> = snapshot
        .catalogs
        .iter()
        .flat_map(|catalog| &catalog.models)
        .map(|model| {
            let provider = snapshot
                .settings
                .providers
                .iter()
                .find(|p| p.id == model.key.provider)
                .map(|p| p.label.as_str())
                .unwrap_or("Unavailable connection");
            SelectChoice::new(value(&model.key), &model.name).in_group(provider)
        })
        .collect();
    if let Some(selected) = selected
        && !choices.iter().any(|choice| choice.value == value(selected))
    {
        // Keep the thread's explicit selection visible without inventing API
        // facts or selecting another model while its catalog is unavailable.
        let description = if snapshot
            .catalogs
            .iter()
            .any(|catalog| catalog.provider == selected.provider)
        {
            "This model is no longer offered · choose another model"
        } else {
            "Catalog unavailable · refresh models to check availability"
        };
        choices.insert(
            0,
            SelectChoice::new(value(selected), &selected.model)
                .describe(description)
                .disabled(),
        );
    }
    if choices.is_empty() {
        choices.push(SelectChoice::new("no-models", "No models loaded").disabled());
    }
    choices
}

fn selection(snapshot: &Snapshot, selected: &str) -> Option<ModelKey> {
    snapshot
        .catalogs
        .iter()
        .flat_map(|catalog| &catalog.models)
        .find(|model| value(&model.key) == selected)
        .map(|model| model.key.clone())
}

fn configure(snapshot: &Snapshot, id: Uuid, model: ModelKey) -> Option<Command> {
    snapshot
        .threads
        .iter()
        .find(|thread| thread.id == id)
        .map(|thread| Command::ConfigureThread {
            id,
            mode: thread.mode,
            model: Some(model),
            subagent_models: thread.subagent_models.clone(),
        })
}

#[component]
fn ModelSetupActions(
    refreshes: Vec<(Uuid, String)>,
    on_refresh: EventHandler<Uuid>,
    on_manage: EventHandler<()>,
) -> Element {
    let mut open = use_signal(|| false);
    rsx! {
        div { class: "a206-model-setup",
            Button {
                class: "a206-model-setup-toggle",
                aria_expanded: "{open()}",
                onclick: move |_| open.toggle(),
                "Model setup"
            }
            if open() {
                div { class: "a206-model-setup-actions",
                    for (provider, label) in refreshes {
                        Button {
                            onclick: move |_| on_refresh.call(provider),
                            "{label}"
                        }
                    }
                    Button {
                        onclick: move |_| on_manage.call(()),
                        "Manage models…"
                    }
                }
            }
        }
    }
}

#[component]
pub(super) fn ModelSelector(
    id: Uuid,
    model: Option<ModelKey>,
    availability: Availability,
) -> Element {
    let state = use_context::<State>();
    let selected = use_memo(move || {
        state
            .data
            .read()
            .thread(id)
            .and_then(|thread| thread.model.as_ref())
            .map(value)
    });
    // The catalogs' models and the connections to refresh, recomputed when the
    // snapshot changes and rendered again only when they do.
    let listed = use_memo(use_reactive!(|model| {
        let snapshot = state.data.read();
        (
            choices(&snapshot, model.as_ref()),
            refresh_actions(&snapshot),
        )
    }));
    let (options, refreshes) = listed();
    rsx! {
        div { class: "a206-model-picker",
            Select {
                class: "a206-compose-select a206-model-select", label: name!("Provider and model"),
                value: ReadSignal::from(selected), availability,
                options, placeholder: "Choose model",
                onchange: move |chosen: String| {
                    // Read current state at activation, preserving concurrent mode
                    // and subagent scope changes and refusing stale catalog choices.
                    if let Some(model) = selection(&state.data.peek(), &chosen) {
                        let command = configure(&state.data.peek(), id, model);
                        if let Some(command) = command { dispatch(state, command); }
                    }
                }
            }
            ModelSetupActions {
                refreshes,
                on_refresh: move |provider| dispatch(state, Command::RefreshCatalog { provider }),
                on_manage: move |_| {
                    state.navigator.push(Route::Providers {});
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{Catalog, Mode, ModelInfo, ProviderApi, ProviderConfig, Thread};

    fn fixture() -> (Snapshot, ModelKey) {
        let mut snapshot = crate::empty_snapshot();
        let provider = ProviderConfig {
            id: Uuid::new_v4(),
            label: Uuid::new_v4().to_string(),
            base_url: "https://example.test".into(),
            api: ProviderApi::default(),
            credential: None,
        };
        let key = ModelKey {
            provider: provider.id,
            model: Uuid::new_v4().to_string(),
        };
        snapshot.settings.providers.push(provider);
        snapshot.catalogs.push(Catalog {
            provider: key.provider,
            source: Uuid::new_v4().to_string(),
            fetched_at: 1,
            expires_at: u64::MAX,
            models: vec![ModelInfo {
                key: key.clone(),
                name: Uuid::new_v4().to_string(),
                context_limit: None,
                output_limit: None,
                input_cost_per_token: None,
                output_cost_per_token: None,
                image_input: None,
                reasoning: None,
                reasoning_efforts: vec![],
            }],
            balance: None,
            balance_currency: None,
            token_balance: None,
        });
        (snapshot, key)
    }

    #[test]
    fn catalog_models_and_setup_actions_are_distinct_choices() {
        let (snapshot, key) = fixture();
        let options = choices(&snapshot, Some(&key));
        assert!(
            options
                .iter()
                .any(|option| option.value == value(&key) && !option.disabled)
        );
        assert_eq!(selection(&snapshot, &value(&key)), Some(key.clone()));
        assert_eq!(selection(&snapshot, "no-models"), None);
        assert_eq!(selection(&snapshot, &Uuid::new_v4().to_string()), None);
        assert!(options.iter().all(|option| option.value != "manage-models"));
        assert_eq!(refresh_actions(&snapshot).len(), 1);
    }

    #[test]
    fn missing_catalog_keeps_selection_visible_and_setup_reachable() {
        let (mut snapshot, key) = fixture();
        snapshot.catalogs.clear();
        let options = choices(&snapshot, Some(&key));
        assert!(
            options
                .iter()
                .any(|option| option.value == value(&key) && option.disabled)
        );
        assert!(
            options
                .iter()
                .any(|option| option.value == value(&key) && option.disabled)
        );
        assert_eq!(selection(&snapshot, &value(&key)), None);
        let empty = choices(&crate::empty_snapshot(), None);
        assert!(empty.iter().all(|option| option.value != "manage-models"));
        assert!(refresh_actions(&crate::empty_snapshot()).is_empty());
    }

    #[test]
    fn retired_models_and_configuring_a_thread_preserve_context() {
        let (mut snapshot, key) = fixture();
        let mut thread = Thread::new("chat".into(), Mode::Code);
        thread.model = Some(key.clone());
        let delegated = ModelKey {
            provider: Uuid::new_v4(),
            model: "delegate-model".into(),
        };
        thread.subagent_models.insert(delegated.clone());
        let id = thread.id;
        snapshot.threads.push(thread);

        snapshot.catalogs[0].models.clear();
        let options = choices(&snapshot, Some(&key));
        assert!(options.iter().any(|option| option.value == value(&key)));

        let Some(Command::ConfigureThread {
            id: configured_id,
            mode,
            model: Some(configured_model),
            subagent_models,
        }) = configure(&snapshot, id, key.clone())
        else {
            panic!("the existing conversation could not be configured");
        };
        assert_eq!(configured_id, id);
        assert_eq!(mode, Mode::Code);
        assert_eq!(configured_model, key);
        assert_eq!(subagent_models, [delegated].into());
        assert!(configure(&snapshot, Uuid::new_v4(), key).is_none());
    }

    #[test]
    fn duplicate_connection_names_get_distinct_refresh_labels() {
        let (mut snapshot, _) = fixture();
        let mut second = snapshot.settings.providers[0].clone();
        second.id = Uuid::new_v4();
        second.base_url = "https://other.example/v1".into();
        snapshot.settings.providers.push(second);

        let actions = refresh_actions(&snapshot);
        assert!(actions[0].1.contains("https://example.test"));
        assert!(actions[1].1.contains("https://other.example"));
        assert_ne!(actions[0].1, actions[1].1);

        snapshot.settings.providers[1].base_url = snapshot.settings.providers[0].base_url.clone();
        let actions = refresh_actions(&snapshot);
        assert!(actions[0].1.contains("connection "));
        assert!(actions[1].1.contains("connection "));
        assert_ne!(actions[0].1, actions[1].1);
    }

    #[test]
    fn setup_toggle_is_a_native_button_and_actions_start_closed() {
        fn render(refreshes: Vec<(Uuid, String)>) -> String {
            #[derive(Props, Clone, PartialEq)]
            struct Shown {
                refreshes: Vec<(Uuid, String)>,
            }
            fn root(props: Shown) -> Element {
                rsx! {
                    ModelSetupActions {
                        refreshes: props.refreshes,
                        on_refresh: |_| {},
                        on_manage: |_| {},
                    }
                }
            }
            let mut dom = VirtualDom::new_with_props(root, Shown { refreshes });
            dom.rebuild_in_place();
            dioxus_ssr::render(&dom)
        }

        let empty = render(vec![]);
        assert!(empty.contains("Model setup"));
        assert!(empty.contains("aria-expanded=\"false\""));
        assert!(empty.contains("type=\"button\""));
        assert!(!empty.contains("a206-model-setup-actions"));
        assert!(!empty.contains("Refresh"));

        let configured_but_unloaded =
            render(vec![(Uuid::new_v4(), "Refresh Example models".into())]);
        assert!(configured_but_unloaded.contains("<button"));
        assert!(configured_but_unloaded.contains("aria-expanded=\"false\""));
        assert!(!configured_but_unloaded.contains("a206-model-setup-actions"));
    }
}
