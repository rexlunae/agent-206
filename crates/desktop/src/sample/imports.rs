//! What a gateway finds at another tool, for the import.
use super::id;
use a206_core::imports::*;
use a206_core::{Command, MessengerKind, ProviderApi, Reply, Snapshot};
use std::collections::BTreeSet;
use std::path::Path;

fn preview(tool: Tool, source: &Path) -> Preview {
    let provider = |label: &str, base_url: &str, action| ProviderImport {
        source_id: label.to_lowercase(),
        preset: None,
        label: label.to_owned(),
        base_url: base_url.to_owned(),
        api: ProviderApi::default(),
        credential: None,
        model_reference: None,
        action,
    };
    let messenger = |name: &str, kind: Option<MessengerKind>, action| MessengerImport {
        source_name: name.to_owned(),
        source_kind: name.to_owned(),
        name: name.to_lowercase(),
        kind,
        endpoint: kind
            .and_then(MessengerKind::default_endpoint)
            .map(str::to_owned),
        login: None,
        format: None,
        allowed_chats: BTreeSet::from(["-100200300".to_owned()]),
        allowed_users: BTreeSet::new(),
        token_left_behind: true,
        action,
    };
    let from_rustyclaw = tool == Tool::RustyClaw;
    let device = ProviderAction::Unsupported {
        reason: UnsupportedProvider::DeviceFlow,
    };
    let unknown = MessengerAction::Unsupported {
        reason: UnsupportedMessenger::UnknownKind,
    };
    let mut providers = vec![provider(
        "Lab gateway",
        "https://llm.example.net/v1",
        ProviderAction::Add,
    )];
    let mut messengers = Vec::new();
    if from_rustyclaw {
        let existing = ProviderAction::AlreadyConfigured { existing: id() };
        let work = "https://models.example.com/v1";
        providers.push(provider("Work account", work, existing));
        providers.push(provider("Copilot", "", device));
        messengers.push(messenger(
            "Telegram",
            Some(MessengerKind::Telegram),
            MessengerAction::Add,
        ));
        messengers.push(messenger("Pager", None, unknown));
    }
    let inactive = |category, count| Inactive { category, count };
    Preview {
        version: PREVIEW_VERSION,
        tool,
        source: source.to_owned(),
        config_sha256: None,
        vault: None,
        providers,
        messengers,
        inactive: vec![
            inactive(InactiveCategory::Hooks, 3),
            inactive(InactiveCategory::McpServers, 2),
            inactive(InactiveCategory::Credentials, 1),
        ],
        unsupported: vec![Unsupported::Conversations],
        personality: None,
    }
}

/// Answers an import, as if what is there already was what it added.
pub fn answers(snapshot: &Snapshot) -> impl Fn(&Command) -> Option<Reply> + 'static {
    let settings = &snapshot.settings;
    let providers: Vec<_> = settings.providers.iter().take(1).map(|p| p.id).collect();
    let names = settings.messengers.iter().take(1);
    let messengers: Vec<_> = names.map(|messenger| messenger.name.clone()).collect();
    let review = |tool, source: &Path| {
        Reply::ImportPreview(Box::new(Review {
            version: REVIEW_VERSION,
            id: id(),
            settings_revision: 0,
            preview: preview(tool, source),
        }))
    };
    move |command| match command {
        Command::PreviewImport { source } => Some(review(Tool::RustyClaw, source)),
        Command::PreviewSourceImport { tool, source } => Some(review(*tool, source)),
        Command::ApplyImport { review, .. } => Some(Reply::ImportApplied(Box::new(Applied {
            receipt: Receipt {
                version: PREVIEW_VERSION,
                id: *review,
                tool: Tool::RustyClaw,
                source: "/home/me/.rustyclaw".into(),
                config_sha256: None,
                applied_at: 0,
                providers_added: providers.clone(),
                messengers_added: messengers.clone(),
                vault_imported: false,
            },
            receipt_error: None,
        }))),
        _ => None,
    }
}
