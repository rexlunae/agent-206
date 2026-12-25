//! A second model provider, a search service and a coding agent. What the
//! models are called and cost is made up anew each time.
use super::{MINUTE, broken, id, name};
use a206_core::acp_agents::ACP_AGENT_PRESETS;
use a206_core::web_search::{SearchApi, SearchConfig};
use a206_core::{BackendConfig, Catalog, CodingBackend, ProviderConfig};

/// A provider on the internet, and what its API said of its models.
pub fn hosted(now: u64) -> (ProviderConfig, Catalog) {
    let provider = ProviderConfig {
        id: id(),
        label: "Work account".to_owned(),
        base_url: "https://models.example.com/v1".to_owned(),
        credential: Some("work-account".to_owned()),
        api: Default::default(),
        shared: false,
    };
    let models = (0..40).map(|_| {
        let model = name("hosted");
        let [a, b, ..] = *id().as_bytes();
        let (small, large) = (u64::from(a) + 1, u64::from(b) + 1);
        serde_json::json!({
            "key": { "provider": provider.id, "model": model },
            "name": model,
            "context_limit": large * 1024,
            "input_cost_per_token": small as f64 / 1e8,
            "output_cost_per_token": large as f64 / 1e7,
            "reasoning": small.is_multiple_of(2),
        })
    });
    let catalog = serde_json::from_value(serde_json::json!({
        "provider": provider.id,
        "source": "sample",
        "fetched_at": now - 5 * MINUTE,
        "expires_at": now + 60 * MINUTE,
        "models": models.collect::<Vec<_>>(),
        "balance": f64::from(id().as_bytes()[0]) / 4.0,
        "balance_currency": "USD",
    }))
    .unwrap_or_else(broken);
    (provider, catalog)
}

pub fn search() -> SearchConfig {
    let mut service = SearchConfig::new(
        "My search".to_owned(),
        SearchApi::ALL[0],
        "search-key".to_owned(),
    );
    service.id = id();
    service
}

/// A coding agent with its own sign-in.
pub fn coding_agent() -> BackendConfig {
    let preset = &ACP_AGENT_PRESETS[0];
    let folder = format!("/opt/{}", preset.id);
    BackendConfig {
        kind: CodingBackend::Acp,
        executable: format!("{folder}/bin/{}", preset.program),
        runtime_root: folder,
        adapter_script: None,
        program_directories: false,
        agent: Some(preset.agent()),
    }
}
