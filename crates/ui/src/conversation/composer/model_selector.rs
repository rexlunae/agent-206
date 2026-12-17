//! Choosing where a conversation's replies come from, in two steps: the
//! connection (provider), then one of its models. Switching the provider loads
//! that provider's model list afresh before the model selector offers it.
use crate::{State, dispatch, route::Route};
use a206_core::{
    CodingBackend, Command, ErrorReport, JoshuaInstanceState, JoshuaRunState, ModelKey, Reply,
    Snapshot,
};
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

/// Each connection's name, told apart from others with the same name by its
/// address, or by its id where the address is shared too.
fn provider_names(snapshot: &Snapshot) -> Vec<(Uuid, String)> {
    let providers = &snapshot.settings.providers;
    providers
        .iter()
        .map(|provider| {
            let duplicates: Vec<_> = providers
                .iter()
                .filter(|other| other.label == provider.label)
                .collect();
            if duplicates.len() == 1 {
                return (provider.id, provider.label.clone());
            }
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
            (provider.id, format!("{} ({suffix})", provider.label))
        })
        .zip(providers)
        .map(|((id, name), provider)| (id, crate::shared_providers::named(provider, name)))
        .collect()
}

/// The value an ACP agent has among the providers.
fn agent_value(agent: &str) -> String {
    format!("acp:{agent}")
}

/// The model connections, then the ACP agents, which run under their vendor's
/// own sign-in and choose their own model. Agents are offered only where the
/// conversation may move to one (`agents_offered`); the agent it already runs
/// on is always listed, so it shows.
fn provider_choices(
    snapshot: &Snapshot,
    agents_offered: bool,
    current: Option<&str>,
) -> Vec<SelectChoice> {
    let agents: Vec<_> = snapshot
        .settings
        .backends
        .iter()
        .filter_map(|backend| backend.agent.as_ref())
        .filter(|agent| agents_offered || current == Some(agent.id.as_str()))
        .map(|agent| {
            SelectChoice::new(agent_value(&agent.id), &agent.label)
                .in_group("Agents with their own sign-in")
        })
        .collect();
    let mut choices: Vec<_> = provider_names(snapshot)
        .into_iter()
        .map(|(id, name)| {
            let choice = SelectChoice::new(id.to_string(), name);
            if agents.is_empty() {
                choice
            } else {
                choice.in_group("Connections")
            }
        })
        .collect();
    if choices.is_empty() && agents.is_empty() {
        choices.push(SelectChoice::new("no-providers", "No connections").disabled());
    }
    choices.extend(agents);
    choices
}

/// The grants a conversation keeps on `backend`: those it can be held to.
fn kept_grants(
    snapshot: &Snapshot,
    id: Uuid,
    backend: CodingBackend,
) -> std::collections::BTreeSet<a206_core::Capability> {
    snapshot
        .thread(id)
        .map(|thread| {
            thread
                .grant
                .capabilities
                .iter()
                .copied()
                .filter(|capability| backend.grantable().contains(capability))
                .collect()
        })
        .unwrap_or_default()
}

/// Where the shown provider's model list is in being loaded afresh.
#[derive(Debug, Clone, PartialEq)]
enum Load {
    /// Nothing asked for: the list the gateway has is shown.
    Settled,
    /// Asked for this provider's list.
    Loading(Uuid),
    /// The gateway fetched this provider's list at this time; until the
    /// snapshot carries it, the list is still loading.
    Fetched(Uuid, u64),
    /// The provider's list could not be loaded.
    Failed(Uuid, ErrorReport),
}

impl Load {
    /// Whether the fresh list for `provider` is still on its way.
    fn pending(&self, snapshot: &Snapshot, provider: Uuid) -> bool {
        match self {
            Self::Loading(asked) => *asked == provider,
            Self::Fetched(asked, at) => {
                *asked == provider
                    && !snapshot
                        .catalogs
                        .iter()
                        .any(|catalog| catalog.provider == provider && catalog.fetched_at >= *at)
            }
            Self::Settled | Self::Failed(..) => false,
        }
    }
}

fn joshua_for_provider(snapshot: &Snapshot, provider: Uuid) -> Option<&JoshuaInstanceState> {
    snapshot
        .joshua_instances
        .iter()
        .find(|inst| inst.provider_id == Some(provider))
}

fn joshua_inactive_choice(inst: &JoshuaInstanceState) -> Option<SelectChoice> {
    match &inst.run_state {
        JoshuaRunState::Running { .. } => None,
        JoshuaRunState::Stopped => Some(
            SelectChoice::new("joshua-stopped", format!("{} is stopped", inst.config.name))
                .describe("Start it in Settings → Joshua to load models")
                .disabled(),
        ),
        JoshuaRunState::Starting => Some(
            SelectChoice::new(
                "joshua-starting",
                format!("{} is starting…", inst.config.name),
            )
            .describe("Wait a moment, then reload the model list")
            .disabled(),
        ),
        JoshuaRunState::Error { message } => Some(
            SelectChoice::new(
                "joshua-error",
                format!("{} failed to start", inst.config.name),
            )
            .describe(message)
            .disabled(),
        ),
    }
}

fn model_choices(
    snapshot: &Snapshot,
    provider: Option<Uuid>,
    selected: Option<&ModelKey>,
    load: &Load,
) -> Vec<SelectChoice> {
    let Some(provider) = provider else {
        return vec![SelectChoice::new("no-models", "Add a connection first").disabled()];
    };
    if load.pending(snapshot, provider) {
        return vec![SelectChoice::new("loading", "Loading models…").disabled()];
    }
    let mut choices = Vec::new();
    let inactive_joshua = joshua_for_provider(snapshot, provider).and_then(joshua_inactive_choice);
    if let Some(notice) = inactive_joshua {
        choices.push(notice);
    } else if let Load::Failed(failed, report) = load
        && *failed == provider
    {
        choices.push(
            SelectChoice::new("load-failed", "Couldn't load the model list")
                .describe(&report.message)
                .disabled(),
        );
    }
    let catalog = snapshot
        .catalogs
        .iter()
        .find(|catalog| catalog.provider == provider);
    choices.extend(
        catalog
            .into_iter()
            .flat_map(|catalog| &catalog.models)
            .map(|model| SelectChoice::new(value(&model.key), &model.name)),
    );
    if let Some(selected) = selected.filter(|selected| selected.provider == provider)
        && !choices.iter().any(|choice| choice.value == value(selected))
    {
        // Keep the conversation's explicit choice visible without selecting
        // another model while it is not offered.
        let description = if catalog.is_some() {
            "This model is no longer offered · choose another model"
        } else {
            "Model list unavailable · refresh it to check"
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

/// A provider chosen in the composer before one of its models is: until a
/// model is chosen, the conversation still replies through `from`.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Switch {
    conversation: Uuid,
    provider: Uuid,
    from: Option<ModelKey>,
}

/// The provider `switch` shows instead of the conversation's own, while the
/// conversation `id` has not taken a model from it. Any change to the
/// conversation's model (chosen here, by `/model` or elsewhere) ends it.
pub(super) fn switched_to(
    switch: Option<&Switch>,
    id: Uuid,
    model: Option<&ModelKey>,
) -> Option<Uuid> {
    let switch = switch?;
    (switch.conversation == id
        && switch.from.as_ref() == model
        && Some(switch.provider) != model.map(|model| model.provider))
    .then_some(switch.provider)
}

/// The composer's provider switch, shared so it can hold back a message
/// that would go to a provider no longer shown.
pub(super) type Switching = Signal<Option<Switch>>;

#[component]
pub(super) fn ModelSelector(
    id: Uuid,
    model: Option<ModelKey>,
    /// The ACP agent the conversation runs on, if it runs on one.
    agent: Option<String>,
    /// Whether the conversation may move onto an ACP agent: not a delegated
    /// one, whose backend is its delegator's choice, nor one a messenger chat
    /// shares, since an agent runs under the user's private sign-in.
    agents_offered: bool,
    /// Whether the conversation's backend is fixed (a delegated one): it
    /// cannot leave the agent it runs on.
    backend_fixed: bool,
    availability: Availability,
    switching: Switching,
) -> Element {
    let mut state = use_context::<State>();
    let mut load = use_signal(|| Load::Settled);
    let providers = use_memo(use_reactive!(|agent, agents_offered| {
        provider_choices(&state.data.read(), agents_offered, agent.as_deref())
    }));
    // The ACP agent shown, unless the user has switched to a connection.
    let shown_agent = use_memo(use_reactive!(|agent, model, id| {
        agent.filter(|_| switched_to(switching.read().as_ref(), id, model.as_ref()).is_none())
    }));
    // The provider the user switched to in this conversation; until then,
    // and in another conversation, the conversation's own.
    let provider = use_memo(use_reactive!(|model, id| {
        switched_to(switching.read().as_ref(), id, model.as_ref())
            .or(model.as_ref().map(|model| model.provider))
            .or_else(|| {
                state
                    .data
                    .read()
                    .settings
                    .providers
                    .first()
                    .map(|provider| provider.id)
            })
    }));
    let shown_provider = use_memo(move || match shown_agent() {
        Some(agent) => Some(agent_value(&agent)),
        None => provider().map(|provider| provider.to_string()),
    });
    let selected = use_memo(use_reactive!(|model| {
        model
            .as_ref()
            .filter(|model| shown_agent.read().is_none() && Some(model.provider) == provider())
            .map(value)
    }));
    let models = use_memo(use_reactive!(|model| {
        if shown_agent.read().is_some() {
            return vec![SelectChoice::new("agent-model", "Chosen by the agent").disabled()];
        }
        model_choices(&state.data.read(), provider(), model.as_ref(), &load())
    }));
    // Loads the provider's model list afresh; a reply for a provider no longer
    // shown changes nothing.
    let reload = use_callback(move |provider: Uuid| {
        load.set(Load::Loading(provider));
        spawn(async move {
            let outcome = crate::call(Command::RefreshCatalog { provider }).await;
            if *load.peek() != Load::Loading(provider) {
                return;
            }
            let refreshed = matches!(outcome, Ok(Reply::Catalog(_)));
            load.set(match outcome {
                Ok(Reply::Catalog(catalog)) => Load::Fetched(provider, catalog.fetched_at),
                Ok(_) => Load::Settled,
                Err(report) => {
                    crate::error::record("refresh_catalog", &report);
                    // The whole report, causes included, goes where every
                    // failed request shows; the list keeps a short note.
                    state.error.set(Some(report.clone()));
                    Load::Failed(provider, report)
                }
            });
            if refreshed {
                crate::refresh(state).await;
            }
        });
    });
    let busy = use_memo(move || {
        provider().is_some_and(|provider| load.read().pending(&state.data.read(), provider))
    });
    let is_joshua = use_memo(move || {
        provider()
            .filter(|_| shown_agent.read().is_none())
            .is_some_and(|id| joshua_for_provider(&state.data.read(), id).is_some())
    });
    // A main profile provider in a sealed environment (ENV-018).
    let not_secured = use_memo(move || {
        provider()
            .filter(|_| shown_agent.read().is_none())
            .is_some_and(|id| state.data.read().provider(id).is_some_and(|p| p.shared))
    });
    let current = provider().filter(|_| shown_agent.read().is_none());
    let on_agent = agent.is_some();
    rsx! {
        div { class: "a206-model-picker",
            Select {
                class: "a206-compose-select a206-provider-select", label: name!("Provider"),
                value: ReadSignal::from(shown_provider),
                availability: if backend_fixed && agent.is_some() { Availability::Disabled } else { availability.clone() },
                options: providers(), placeholder: "Choose provider",
                onchange: move |chosen: String| {
                    if let Some(agent) = chosen.strip_prefix("acp:") {
                        // An agent needs no model: nothing is held back.
                        switching.set(None);
                        let capabilities = kept_grants(&state.data.peek(), id, CodingBackend::Acp);
                        dispatch(state, Command::SetAcpAgent { thread: id, agent: agent.to_owned(), capabilities });
                        return;
                    }
                    let Ok(chosen) = chosen.parse::<Uuid>() else { return };
                    let leaving_agent = shown_agent.peek().is_some();
                    if !leaving_agent && Some(chosen) == provider() {
                        return;
                    }
                    // Back on the conversation's own provider nothing is held
                    // back; on another, sending waits for one of its models.
                    let own = Some(chosen) == model.as_ref().map(|model| model.provider);
                    // The conversation still runs on its agent while another
                    // connection's list is only being looked at.
                    if on_agent && own {
                        // The conversation's own model is chosen already: back
                        // to the gateway's own engine, which replies through it.
                        let capabilities = kept_grants(&state.data.peek(), id, CodingBackend::Native);
                        dispatch(state, Command::SetBackend { thread: id, backend: CodingBackend::Native, capabilities });
                    }
                    switching.set((!own).then(|| Switch {
                        conversation: id,
                        provider: chosen,
                        from: model.clone(),
                    }));
                    reload.call(chosen);
                }
            }
            Select {
                class: "a206-compose-select a206-model-select", label: name!("Model"),
                value: ReadSignal::from(selected), availability: availability.clone(),
                options: models(), placeholder: "Choose model",
                onchange: move |chosen: String| {
                    // Read current state at activation, preserving concurrent mode
                    // and subagent scope changes and refusing stale catalog choices.
                    let Some(model) = selection(&state.data.peek(), &chosen) else { return };
                    let Some(command) = configure(&state.data.peek(), id, model) else { return };
                    if !on_agent {
                        dispatch(state, command);
                        return;
                    }
                    // Leaving an agent: only now that a model is chosen does the
                    // conversation move to the gateway's own engine, so a switch
                    // left unfinished keeps it on the agent.
                    let capabilities = kept_grants(&state.data.peek(), id, CodingBackend::Native);
                    // Like `dispatch`, it outlives this selector: leaving the
                    // conversation must not stop it between the two steps.
                    dioxus::core::spawn_forever(async move {
                        let moved = async {
                            crate::call(command).await?;
                            crate::call(Command::SetBackend { thread: id, backend: CodingBackend::Native, capabilities }).await
                        };
                        match moved.await {
                            Ok(_) => state.error.set(None),
                            Err(report) => {
                                crate::error::record("leave_acp_agent", &report);
                                state.error.set(Some(report));
                            }
                        }
                        crate::refresh(state).await;
                    });
                }
            }
            if not_secured() {
                crate::shared_providers::NotSecured {}
            }
            if let Some(current) = current {
                IconButton { icon: IconName::Refresh, label: name!("Reload the model list"),
                    variant: ButtonVariant::Ghost, size: ButtonSize::Sm,
                    availability: Availability::enabled_when(!busy()),
                    onclick: move |_| reload.call(current),
                }
            }
            IconButton { icon: IconName::Link,
                label: if is_joshua() { name!("Joshua engine settings") } else { name!("Connection settings") },
                title: if is_joshua() { "Joshua engine settings" } else { "Connection settings" },
                aria_haspopup: "dialog",
                variant: ButtonVariant::Ghost, size: ButtonSize::Sm,
                onclick: move |_| {
                    let joshua = is_joshua();
                    if let Some(overlays) = try_consume_context::<crate::overlays::Overlays>() {
                        overlays.open_settings(if joshua {
                            crate::overlays::SettingsSection::Joshua
                        } else {
                            crate::overlays::SettingsSection::Connections
                        });
                    } else if joshua {
                        state.navigator.push(Route::Joshua {});
                    } else {
                        state.navigator.push(Route::Providers {});
                    }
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
            shared: false,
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
                reasoning_object: false,
            }],
            balance: None,
            balance_currency: None,
            token_balance: None,
        });
        (snapshot, key)
    }

    #[test]
    fn the_model_list_holds_only_the_shown_providers_models() {
        let (mut snapshot, key) = fixture();
        let options = model_choices(&snapshot, Some(key.provider), Some(&key), &Load::Settled);
        assert!(
            options
                .iter()
                .any(|option| option.value == value(&key) && !option.disabled)
        );
        assert_eq!(selection(&snapshot, &value(&key)), Some(key.clone()));
        assert_eq!(selection(&snapshot, "no-models"), None);
        assert_eq!(selection(&snapshot, &Uuid::new_v4().to_string()), None);
        // Another provider's list does not include this one's model, nor the
        // conversation's choice from this one.
        let other = Uuid::new_v4();
        let mut catalog = snapshot.catalogs[0].clone();
        catalog.provider = other;
        catalog.models[0].key = ModelKey {
            provider: other,
            model: "other-model".into(),
        };
        snapshot.catalogs.push(catalog);
        let options = model_choices(&snapshot, Some(other), Some(&key), &Load::Settled);
        assert_eq!(options.len(), 1, "{options:?}");
        assert_eq!(options[0].value, format!("{other}:other-model"));
        assert_eq!(provider_choices(&snapshot, true, None).len(), 1);
    }

    #[test]
    fn a_switched_provider_offers_no_model_until_its_fresh_list_arrives() {
        let (mut snapshot, key) = fixture();
        let provider = key.provider;
        let loading = model_choices(&snapshot, Some(provider), None, &Load::Loading(provider));
        assert_eq!(loading.len(), 1);
        assert!(loading[0].disabled && loading[0].label.contains("Loading"));
        // The gateway answered with a list fetched later than the one the
        // snapshot still holds: loading until the snapshot catches up.
        let fetched = Load::Fetched(provider, 2);
        assert!(fetched.pending(&snapshot, provider));
        assert!(model_choices(&snapshot, Some(provider), None, &fetched)[0].disabled);
        snapshot.catalogs[0].fetched_at = 2;
        assert!(!fetched.pending(&snapshot, provider));
        assert!(
            model_choices(&snapshot, Some(provider), None, &fetched)
                .iter()
                .any(|option| option.value == value(&key) && !option.disabled)
        );
        // Loading another provider's list leaves this one's alone.
        assert!(!Load::Loading(Uuid::new_v4()).pending(&snapshot, provider));
    }

    /// Choosing another provider asks for its list afresh and the model
    /// selector then offers that provider's models alone; here the test
    /// gateway refuses, so the list says it could not load.
    #[test]
    fn switching_the_provider_reloads_and_shows_only_its_models() {
        let (mut snapshot, key) = fixture();
        let key_provider = key.provider;
        let first_model = snapshot.catalogs[0].models[0].name.clone();
        let mut second = snapshot.settings.providers[0].clone();
        second.id = Uuid::new_v4();
        second.label = "Second connection".into();
        let mut catalog = snapshot.catalogs[0].clone();
        catalog.provider = second.id;
        catalog.models[0].key = ModelKey {
            provider: second.id,
            model: "second-model".into(),
        };
        catalog.models[0].name = "Second model".into();
        snapshot.settings.providers.push(second.clone());
        snapshot.catalogs.push(catalog);
        let mut thread = Thread::new("chat".into(), Mode::Code);
        thread.model = Some(key.clone());
        let id = thread.id;
        snapshot.threads.push(thread);

        let model = Some(key);
        let mut page = crate::route::tests::Live::page(snapshot, move || {
            let switching = use_signal(|| None);
            // What the composer reads to hold back a message.
            let held = switched_to(switching.read().as_ref(), id, model.as_ref()).is_some();
            rsx! {
                ModelSelector { id, model: model.clone(), agent: None, agents_offered: true, backend_fixed: false, availability: Availability::Enabled, switching }
                if held { "Sending held" }
            }
        });
        let html = page.html();
        assert!(html.contains(&first_model) && !html.contains("Second model"));
        assert!(!html.contains("Sending held"));

        page.choose("Provider", &second.id.to_string());
        let html = page.html();
        assert!(
            html.contains("Couldn&#39;t load the model list")
                || html.contains("Couldn't load the model list"),
            "{html}"
        );
        assert!(html.contains("Second model"), "{html}");
        assert!(!html.contains(&first_model), "{html}");
        // No model of the second provider is chosen: a message would still
        // go to the first, so none is sent.
        assert!(html.contains("Sending held"), "{html}");
        // Back on the conversation's own provider, sending goes on.
        page.choose("Provider", &key_provider.to_string());
        assert!(!page.html().contains("Sending held"));
    }

    /// An ACP agent is a provider: it is offered with the connections, and a
    /// conversation on one shows it, with its model left to the agent.
    /// Choosing a connection from it holds sending until one of its models is
    /// chosen, as any switch does.
    #[test]
    fn an_acp_agent_is_a_provider_that_chooses_its_own_model() {
        let (mut snapshot, key) = fixture();
        let agent = a206_core::acp_agents::ACP_AGENT_PRESETS[0].agent();
        snapshot.settings.backends.push(a206_core::BackendConfig {
            kind: CodingBackend::Acp,
            executable: "/bin/agent".into(),
            runtime_root: "/opt/agent".into(),
            adapter_script: None,
            program_directories: false,
            agent: Some(agent.clone()),
        });
        let choices = provider_choices(&snapshot, true, None);
        assert_eq!(choices.len(), 2, "{choices:?}");
        assert_eq!(choices[1].value, agent_value(&agent.id));
        assert!(choices.iter().all(|choice| choice.group.is_some()));
        // Where the conversation cannot move onto an agent (a delegated one,
        // or one a messenger chat shares), none is offered, except the agent
        // it already runs on, so that shows.
        assert_eq!(provider_choices(&snapshot, false, None).len(), 1);
        let current = provider_choices(&snapshot, false, Some(&agent.id));
        assert_eq!(current.len(), 2);
        assert_eq!(current[1].value, agent_value(&agent.id));
        let mut second = snapshot.settings.providers[0].clone();
        second.id = Uuid::new_v4();
        second.label = "Second connection".into();
        snapshot.settings.providers.push(second.clone());
        let mut thread = Thread::new("chat".into(), Mode::Code);
        thread.model = Some(key.clone());
        let id = thread.id;
        snapshot.threads.push(thread);

        let model = Some(key);
        let on = Some(agent.id.clone());
        let mut page = crate::route::tests::Live::page(snapshot, move || {
            let switching = use_signal(|| None);
            let held = switched_to(switching.read().as_ref(), id, model.as_ref()).is_some();
            rsx! {
                ModelSelector { id, model: model.clone(), agent: on.clone(), agents_offered: true, backend_fixed: false, availability: Availability::Enabled, switching }
                if held { "Sending held" }
            }
        });
        let html = page.html();
        assert!(html.contains("Chosen by the agent"), "{html}");
        assert!(!html.contains("Reload the model list"), "{html}");
        page.choose("Provider", &second.id.to_string());
        let html = page.html();
        assert!(!html.contains("Chosen by the agent"), "{html}");
        assert!(html.contains("Sending held"), "{html}");
    }

    /// A switch lasts only until the conversation's model changes, wherever
    /// it was changed from, and only in the conversation it was made in.
    #[test]
    fn a_provider_switch_ends_when_the_model_changes() {
        let (_, key) = fixture();
        let id = Uuid::new_v4();
        let other = Uuid::new_v4();
        let switch = Switch {
            conversation: id,
            provider: other,
            from: Some(key.clone()),
        };
        assert_eq!(switched_to(Some(&switch), id, Some(&key)), Some(other));
        assert_eq!(switched_to(Some(&switch), Uuid::new_v4(), Some(&key)), None);
        // Chosen from the new provider, or set by `/model` to any model.
        let chosen = ModelKey {
            provider: other,
            model: "chosen".into(),
        };
        assert_eq!(switched_to(Some(&switch), id, Some(&chosen)), None);
        let elsewhere = ModelKey {
            provider: key.provider,
            model: "elsewhere".into(),
        };
        assert_eq!(switched_to(Some(&switch), id, Some(&elsewhere)), None);
        // A conversation without a model shows the switched-to provider.
        let unset = Switch {
            from: None,
            ..switch
        };
        assert_eq!(switched_to(Some(&unset), id, None), Some(other));
    }

    #[test]
    fn a_failed_load_says_so_and_keeps_the_last_list() {
        let (snapshot, key) = fixture();
        let failed = Load::Failed(
            key.provider,
            ErrorReport::new(a206_core::ErrorKind::Provider, "HTTP 503"),
        );
        let options = model_choices(&snapshot, Some(key.provider), None, &failed);
        assert!(options[0].disabled && options[0].label.contains("Couldn't load"));
        assert!(options.iter().any(|option| option.value == value(&key)));
    }

    #[test]
    fn missing_catalog_keeps_selection_visible() {
        let (mut snapshot, key) = fixture();
        snapshot.catalogs.clear();
        let options = model_choices(&snapshot, Some(key.provider), Some(&key), &Load::Settled);
        assert!(
            options
                .iter()
                .any(|option| option.value == value(&key) && option.disabled)
        );
        assert_eq!(selection(&snapshot, &value(&key)), None);
        let empty = crate::empty_snapshot();
        assert!(model_choices(&empty, None, None, &Load::Settled)[0].disabled);
        assert!(provider_choices(&empty, true, None)[0].disabled);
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
        let options = model_choices(&snapshot, Some(key.provider), Some(&key), &Load::Settled);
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
    fn duplicate_connection_names_are_told_apart() {
        let (mut snapshot, _) = fixture();
        let mut second = snapshot.settings.providers[0].clone();
        second.id = Uuid::new_v4();
        second.base_url = "https://other.example/v1".into();
        snapshot.settings.providers.push(second);

        let names = provider_names(&snapshot);
        assert!(names[0].1.contains("https://example.test"));
        assert!(names[1].1.contains("https://other.example"));
        assert_ne!(names[0].1, names[1].1);

        snapshot.settings.providers[1].base_url = snapshot.settings.providers[0].base_url.clone();
        let names = provider_names(&snapshot);
        assert!(names[0].1.contains("connection "));
        assert!(names[1].1.contains("connection "));
        assert_ne!(names[0].1, names[1].1);
    }

    /// ENV-018: the main profile's providers say they are not secured.
    #[test]
    fn shared_connections_are_named_not_secured() {
        let (mut snapshot, _) = fixture();
        let mut shared = snapshot.settings.providers[0].clone();
        shared.id = Uuid::new_v4();
        shared.label = "Main".into();
        shared.shared = true;
        snapshot.settings.providers.push(shared);
        let names = provider_names(&snapshot);
        assert!(!names[0].1.contains("Not secured"));
        assert_eq!(names[1].1, "Main · Not secured");
    }

    #[test]
    fn stopped_and_errored_joshua_providers_explain_how_to_load_models() {
        let (mut snapshot, key) = fixture();
        snapshot.catalogs.clear();
        let mut instance = JoshuaInstanceState::new(a206_core::JoshuaInstanceConfig {
            id: Uuid::new_v4(),
            name: "Local Joshua".into(),
            host: a206_core::JoshuaHost::Local,
            embedded: false,
            local_port: 8331,
            models_dir: "~/models".into(),
            options: a206_core::JoshuaServeOptions::default(),
            credential: None,
            auto_register_provider: true,
            build_backends: None,
            expose: None,
        });
        instance.provider_id = Some(key.provider);
        snapshot.joshua_instances.push(instance);

        let failed = Load::Failed(
            key.provider,
            ErrorReport::new(a206_core::ErrorKind::Unavailable, "Connection refused"),
        );
        let stopped = model_choices(&snapshot, Some(key.provider), None, &failed);
        assert!(stopped[0].disabled);
        assert!(stopped[0].label.contains("Local Joshua is stopped"));
        assert!(
            stopped[0]
                .description
                .as_deref()
                .is_some_and(|d| d.contains("Settings → Joshua"))
        );

        snapshot.joshua_instances[0].run_state = JoshuaRunState::Starting;
        let starting = model_choices(&snapshot, Some(key.provider), None, &Load::Settled);
        assert!(starting[0].disabled);
        assert!(starting[0].label.contains("Local Joshua is starting"));

        snapshot.joshua_instances[0].run_state = JoshuaRunState::Error {
            message: "HTTP 401".into(),
        };
        let errored = model_choices(&snapshot, Some(key.provider), None, &Load::Settled);
        assert!(errored[0].disabled);
        assert!(errored[0].label.contains("Local Joshua failed to start"));
        assert_eq!(errored[0].description.as_deref(), Some("HTTP 401"));
    }
}
