//! Shared user review of a gateway-host installation. No secret inputs.
use crate::{call, error::ErrorNotice};
use a206_core::{Command, ErrorKind, ErrorReport, Reply, imports::*};
use fc_dioxus::prelude::*;

fn reviewed(reply: Reply, tool: Tool) -> Result<Review, ErrorReport> {
    match reply {
        Reply::ImportPreview(review)
            if review.version == REVIEW_VERSION
                && review.preview.version == PREVIEW_VERSION
                && review.preview.tool == tool =>
        {
            Ok(*review)
        }
        Reply::ImportPreview(_) => Err(ErrorReport::new(
            ErrorKind::Protocol,
            "Gateway import review version or source tool is unsupported. Update the gateway and preview again.",
        )),
        Reply::Error(error) => Err(error),
        _ => Err(ErrorReport::new(
            ErrorKind::Protocol,
            "Gateway did not return an import preview.",
        )),
    }
}
fn applied(reply: Reply) -> Result<Applied, ErrorReport> {
    match reply {
        Reply::ImportApplied(result) => Ok(*result),
        Reply::Error(error) => Err(error),
        _ => Err(ErrorReport::new(
            ErrorKind::Protocol,
            "Gateway did not confirm the import. Refresh settings before retrying.",
        )),
    }
}

async fn finish_application(
    reply: Result<Reply, ErrorReport>,
    refresh: impl std::future::Future<Output = ()>,
) -> Result<Applied, ErrorReport> {
    let value = applied(reply?)?;
    // Publish confirmation only after the shared snapshot refresh has run.
    // Keep receipt failures in the confirmed partial result across the await.
    refresh.await;
    Ok(value)
}

/// The parts of an import, shown one at a time.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Part {
    Source,
    Choose,
    Done,
}
impl Part {
    const ALL: [Part; 3] = [Self::Source, Self::Choose, Self::Done];
    fn title(self) -> &'static str {
        match self {
            Self::Source => "Source",
            Self::Choose => "Choose what to add",
            Self::Done => "Import",
        }
    }
    /// How this part stands, given whether a review exists and how applying it went.
    fn state(self, reviewed: bool, outcome: Option<bool>) -> StepState {
        match (self, outcome) {
            (Self::Done, Some(false)) => StepState::Failed,
            (Self::Done, Some(true)) | (Self::Choose, Some(_)) => StepState::Complete,
            (Self::Source, _) if reviewed => StepState::Complete,
            _ => StepState::Upcoming,
        }
    }
    /// Whether this part can be opened: a source can always be chosen again,
    /// and the review once there is one. While the gateway applies the
    /// review none can, so the review (and the task waiting for the
    /// gateway's answer) stays mounted until the answer arrives.
    fn reachable(self, reviewed: bool, outcome: Option<bool>, applying: bool) -> bool {
        if applying {
            return false;
        }
        match self {
            Self::Source => true,
            Self::Choose => reviewed,
            Self::Done => outcome.is_some(),
        }
    }
}

/// The old address of Import: the import dialog over Home.
#[component]
pub(crate) fn Imports() -> Element {
    rsx! { crate::tasks::OpenOver { task: crate::tasks::Task::Import, over: crate::route::Route::Workspace {} } }
}

/// The import, one step at a time, in a dialog over the page it was opened
/// from. What import leaves out is folded at the end.
#[component]
pub(crate) fn ImportDialog(onclose: EventHandler<()>) -> Element {
    let mut source = use_signal(String::new);
    let mut review = use_signal(|| None::<Review>);
    let mut failure = use_signal(|| None::<ErrorReport>);
    let mut busy = use_signal(|| false);
    let mut tool = use_signal(|| Tool::RustyClaw);
    let mut at = use_signal(|| Part::Source);
    // While the gateway applies the import, the dialog stays: its answer
    // (the receipt, or why it failed) is shown nowhere else.
    let applying = use_signal(|| false);
    // How applying the current review went: nothing yet, confirmed or refused.
    let mut outcome = use_signal(|| None::<bool>);
    let tool_value = use_memo(move || Some(tool().label().to_owned()));
    let shown = at();
    let has_review = review.read().is_some();
    let choose = use_callback(move |part: Part| {
        if part.reachable(review.peek().is_some(), *outcome.peek(), *applying.peek()) {
            at.set(part);
        }
    });
    let mut forget = move || {
        review.set(None);
        failure.set(None);
        outcome.set(None);
    };
    rsx! { Dialog { open: true, onclose: move |_| if !applying() { onclose.call(()) }, title: rsx! { "Import settings" }, size: DialogSize::Xl, scrollable: true,
        footer: rsx! { ImportFooter { shown, has_review, busy: busy(), applying: applying(), ready: !source().trim().is_empty(), onchoose: choose, onclose,
            onpreview: move |_| {
                busy.set(true); forget();
                let source = source();
                let tool = tool();
                spawn(async move {
                    let command = match tool { Tool::RustyClaw => Command::PreviewImport { source: source.into() }, Tool::ClaudeCode | Tool::Codex => Command::PreviewSourceImport { tool, source: source.into() } };
                    match call(command).await.and_then(|reply| reviewed(reply, tool)) {
                        Ok(result) => { review.set(Some(result)); at.set(Part::Choose); }
                        Err(error) => failure.set(Some(error)),
                    }
                    busy.set(false);
                });
            } } },
            Stack {
                // Its links would close the wizard before it shows the result.
                if !applying() {
                    crate::app_requests::RequestsAt { place: a206_core::app::Place::Import }
                }
                Steps { label: name!("Import steps"),
                    for part in Part::ALL {
                        ImportStep { key: "{part:?}", part, current: part == shown, state: part.state(has_review, outcome()),
                            reachable: part.reachable(has_review, outcome(), applying()), onchoose: choose }
                    }
                }
                if shown == Part::Source {
                    Text { tone: TextTone::Muted, "The path is on the gateway host, including when you connect remotely." }
                    Field { label: rsx! { "Source tool" }, Select { label: name!("Import source tool"), value: ReadSignal::from(tool_value), availability: Availability::enabled_when(!busy()), options: Tool::ALL.into_iter().map(|tool| SelectChoice::new(tool.label(), tool.label())).collect(), onchange: move |value: String| { tool.set(Tool::ALL.into_iter().find(|tool| tool.label() == value).unwrap_or(Tool::RustyClaw)); forget(); } } }
                    Field { label: rsx! { "Settings directory" }, hint: rsx! { {source_hint(tool())} },
                        Input { value: ReadSignal::from(source), availability: Availability::enabled_when(!busy()), placeholder: "/absolute/settings/directory", oninput: move |value| { source.set(value); forget(); } }
                    }
                    if let Some(report) = failure() { ErrorNotice { report, title: "Import preview unavailable".to_string() } }
                }
                // The review stays mounted while the source is shown again, so
                // what was ticked is still ticked on the way back.
                if let Some(value) = review() {
                    div { hidden: shown == Part::Source,
                        ReviewPanel { key: "{value.id}", review: value, outcome, applying, onsettled: move |_| at.set(Part::Done) }
                    }
                }
                if shown == Part::Source {
                    Disclosure { summary: rsx! { "What import leaves out" }, hint: rsx! { "Credentials, vaults and other tools" },
                        p { "Import adds selected connection settings and supported disabled messengers. It does not import vaults, plaintext credentials, grants, hooks, plugins or MCP servers. Review a password-protected RustyClaw vault separately on Security or with `agent206 vault import`. Codex conversations and instructions, and Cline, DeepSeek Harness and other adapters, are still planned." }
                    }
                }
            }
    } }
}

/// The dialog's buttons for the step on screen.
#[component]
fn ImportFooter(
    shown: Part,
    has_review: bool,
    busy: bool,
    /// The gateway is applying the import: its answer must arrive here.
    applying: bool,
    ready: bool,
    onchoose: Callback<Part>,
    onclose: EventHandler<()>,
    onpreview: EventHandler<()>,
) -> Element {
    rsx! {
        match shown {
            Part::Source => rsx! {
                Button { variant: ButtonVariant::Ghost, onclick: move |_| onclose.call(()), "Cancel" }
                if has_review {
                    Button { variant: ButtonVariant::Secondary, onclick: move |_| onchoose.call(Part::Choose), "Back to the review" }
                }
                // The gateway validates its own host's path syntax. A web/TUI/
                // desktop client must not apply its platform's filesystem rules.
                Button { variant: ButtonVariant::Primary, availability: Availability::enabled_when(!busy && ready),
                    onclick: move |_| onpreview.call(()),
                    if busy { "Reading source…" } else { "Preview import" } }
            },
            Part::Choose => rsx! {
                Button { variant: ButtonVariant::Ghost, availability: Availability::enabled_when(!applying), onclick: move |_| onclose.call(()), "Cancel" }
                Button { variant: ButtonVariant::Secondary, availability: Availability::enabled_when(!applying), onclick: move |_| onchoose.call(Part::Source), "Back" }
            },
            Part::Done => rsx! {
                Button { variant: ButtonVariant::Primary, onclick: move |_| onclose.call(()), "Done" }
            },
        }
    }
}

/// One part in the list of import steps.
#[component]
fn ImportStep(
    part: Part,
    current: bool,
    state: StepState,
    reachable: bool,
    onchoose: Callback<Part>,
) -> Element {
    let choose = use_callback(move |()| onchoose.call(part));
    rsx! { Step { state, current,
    action: if reachable { StepAction::Button(choose) } else { StepAction::None },
    "{part.title()}" } }
}

#[component]
fn ReviewPanel(
    review: Review,
    outcome: Signal<Option<bool>>,
    mut applying: Signal<bool>,
    onsettled: EventHandler<()>,
) -> Element {
    let state = use_context::<crate::State>();
    let selection = use_signal(Selection::default);
    let mut failure = use_signal(|| None::<ErrorReport>);
    let mut busy = use_signal(|| false);
    let mut result = use_signal(|| None::<Applied>);
    let mut attempted = use_signal(|| false);
    let preview = &review.preview;
    let review_id = review.id;
    let enabled = !busy() && !attempted();
    let valid = selection().valid_for(preview);
    rsx! { Stack {
        Cluster { Text { tag: HtmlTag::H3, type_role: TypeRole::Title, "Review import" } Text { tone: TextTone::Muted, utilities: vec![Utility::BreakAnywhere], "{preview.source.display()}" } }
        p { "Choose each item to add. Existing accounts are kept. Messenger entries stay disabled and require a new vault credential before connecting." }
        Text { tone: TextTone::Muted, "Source labels, model text and credential references are omitted. Custom provider labels are generated. Providers have no credential reference; edit them on Connections before authenticated use." }
        Disclosure { summary: rsx! { "Source and review record" },
            p { "Source tool: {preview.tool.label()}" }
            p { "Configuration SHA-256: {preview.config_sha256.as_deref().unwrap_or(\"No configuration file\")}" }
            p { "Target settings revision: {review.settings_revision}" }
            p { "The gateway rereads the source and checks this revision before applying. A changed source or target requires a new preview." }
        }
        h3 { "Providers ({preview.providers.len()})" }
        if preview.providers.is_empty() { Text { tone: TextTone::Muted, "No provider settings found." } }
        for (index, provider) in preview.providers.iter().enumerate() {
            ProviderRow { key: "provider-{index}", provider: provider.clone(), index, selection, enabled }
        }
        h3 { "Messengers ({preview.messengers.len()})" }
        if preview.messengers.is_empty() { Text { tone: TextTone::Muted, "No messenger settings found." } }
        for (index, messenger) in preview.messengers.iter().enumerate() {
            MessengerRow { key: "messenger-{index}", messenger: messenger.clone(), index, selection, enabled }
        }
        if preview.vault.is_some() { Alert { title: rsx! { "Vault left unchanged" }, "An encrypted vault was found. Review it separately on Security or with `agent206 vault import`. This settings selection does not copy or unlock it." } }
        if !preview.inactive.is_empty() || !preview.unsupported.is_empty() {
            Disclosure { summary: rsx! { "Other data left behind" },
                for item in &preview.inactive { p { "{inactive_label(item.category)}: {item.count}" } }
                for item in &preview.unsupported { p { "{unsupported_label(*item)}" } }
            }
        }
        if let Some(report) = failure() { ErrorNotice { report, title: "Import not confirmed".to_string() } p { "Preview the source again before retrying." } }
        if let Some(applied) = result() {
            Alert { tone: AlertTone::Success, title: rsx! { "Settings imported" }, "Providers added: {applied.receipt.providers_added.len()}. Disabled messengers added: {applied.receipt.messengers_added.len()}. The vault was not changed." }
            if let Some(report) = applied.receipt_error { ErrorNotice { report, title: "Settings saved; import receipt failed".to_string() } }
            else { Text { tone: TextTone::Muted, "Receipt: imports/{applied.receipt.id}.toml on the gateway host." } }
        }
        if !attempted() {
            Cluster { Button { variant: ButtonVariant::Primary, availability: Availability::enabled_when(enabled && valid), onclick: move |_| {
                busy.set(true); applying.set(true); attempted.set(true); failure.set(None);
                let chosen = selection();
                spawn(async move {
                    let response = call(Command::ApplyImport { review: review_id, selection: chosen }).await;
                    match finish_application(response, crate::refresh(state)).await {
                        Ok(value) => { result.set(Some(value)); outcome.set(Some(true)); }
                        Err(error) => { failure.set(Some(error)); outcome.set(Some(false)); }
                    }
                    busy.set(false);
                    applying.set(false);
                    onsettled.call(());
                });
            }, "Import selected settings" } }
        } else if busy() {
            Text { tone: TextTone::Muted, role: "status", "Applying…" }
        }
    } }
}

#[component]
fn ProviderRow(
    provider: ProviderImport,
    index: usize,
    mut selection: Signal<Selection>,
    enabled: bool,
) -> Element {
    let checked = use_memo(move || CheckState::from(selection.read().providers.contains(&index)));
    let available = provider.action == ProviderAction::Add;
    rsx! { Stack {
        Checkbox { label: rsx! { "{provider.label}" }, checked: ReadSignal::from(checked), availability: Availability::enabled_when(enabled && available),
            onchange: move |on| { let mut value = selection.write(); if on { value.providers.insert(index); } else { value.providers.remove(&index); } } }
        Text { tone: TextTone::Muted, "{provider.api.label()} · {provider.base_url}" }
        if !available { Badge { {provider_status(&provider.action)} } }
    } }
}

#[component]
fn MessengerRow(
    messenger: MessengerImport,
    index: usize,
    mut selection: Signal<Selection>,
    enabled: bool,
) -> Element {
    let checked = use_memo(move || CheckState::from(selection.read().messengers.contains(&index)));
    let available = messenger.action == MessengerAction::Add;
    rsx! { Stack {
        Checkbox { label: rsx! { "{messenger.name} · {messenger.source_kind}" }, checked: ReadSignal::from(checked), availability: Availability::enabled_when(enabled && available),
            onchange: move |on| { let mut value = selection.write(); if on { value.messengers.insert(index); } else { value.messengers.remove(&index); } } }
        if available { Badge { "Will be imported disabled" } }
        if !available { Badge { {messenger_status(&messenger.action)} } }
        if let Some(endpoint) = &messenger.endpoint { Text { tone: TextTone::Muted, "{endpoint}" } }
        if let Some(format) = messenger.format { Text { tone: TextTone::Muted, "Send-only webhook · posts as {format.label()}" } }
        if messenger.format.is_none() { Disclosure { summary: rsx! { "Source restrictions: {messenger.allowed_chats.len()} chats · {messenger.allowed_users.len()} senders" },
            p { "Allowed chats: {messenger.allowed_chats.iter().cloned().collect::<Vec<_>>().join(\", \")}" }
            p { "Allowed senders: {messenger.allowed_users.iter().cloned().collect::<Vec<_>>().join(\", \")}" }
        } }
        if messenger.token_left_behind { Text { tone: TextTone::Muted, "Plaintext source credentials are not copied. Imported entries need a vault credential before connecting; existing credentials stay unchanged." } }
    } }
}

fn source_hint(tool: Tool) -> &'static str {
    match tool {
        Tool::RustyClaw => {
            "Enter an absolute installation path. Source files are read-only; nothing is activated during preview."
        }
        Tool::ClaudeCode => {
            "Select one directory containing settings.json, such as ~/.claude or a project's .claude. Only an explicit ANTHROPIC_BASE_URL endpoint is reviewed. Other scopes, shell variables and subscription accounts are not inferred."
        }
        Tool::Codex => {
            "Select one directory containing config.toml, such as ~/.codex or a project's .codex. Only [model_providers] endpoints are reviewed, as OpenAI-compatible connections; test each one after import. Profiles, keys, headers and MCP servers stay behind."
        }
    }
}
fn provider_status(action: &ProviderAction) -> &'static str {
    match action {
        ProviderAction::Add => "Available",
        ProviderAction::AlreadyConfigured { .. } => "Already configured",
        ProviderAction::Unsupported { reason } => match reason {
            UnsupportedProvider::UnknownProvider => "Provider connector not supported",
            UnsupportedProvider::DeviceFlow => "Device-flow sign-in not imported",
            UnsupportedProvider::NoEndpoint => "No API endpoint provided",
            UnsupportedProvider::InvalidEndpoint => "API endpoint refused",
        },
    }
}
fn messenger_status(action: &MessengerAction) -> &'static str {
    match action {
        MessengerAction::Add => "Available",
        MessengerAction::AlreadyConfigured => "Already configured",
        MessengerAction::Unsupported { reason } => match reason {
            UnsupportedMessenger::UnknownKind => "Messenger not supported",
            UnsupportedMessenger::ExternalConfig => "Separate configuration not read",
            UnsupportedMessenger::InvalidChats => "Chat or sender restrictions cannot be preserved",
            UnsupportedMessenger::InvalidEndpoint => "Server endpoint refused",
            UnsupportedMessenger::PlainTextIrc => "Unencrypted IRC refused",
            UnsupportedMessenger::InvalidLogin => "IRC login refused",
            UnsupportedMessenger::NoSignalDaemon => {
                "Connect a user-managed signal-cli daemon separately"
            }
            UnsupportedMessenger::ThroughBeeper => "Connect this service through Beeper separately",
        },
    }
}
fn inactive_label(category: InactiveCategory) -> &'static str {
    match category {
        InactiveCategory::Environment => "Environment settings",
        InactiveCategory::Hooks => "Hooks",
        InactiveCategory::Plugins => "Plugins and marketplaces",
        InactiveCategory::Credentials => "Credentials and helpers",
        InactiveCategory::ModelSelection => "Model choices",
        InactiveCategory::Messengers => "Messengers",
        InactiveCategory::McpServers => "MCP servers",
        InactiveCategory::ToolPermissions => "Tool permission rules",
        InactiveCategory::DisabledToolGroups => "Disabled tool groups",
        InactiveCategory::Services => "Services",
        InactiveCategory::Engines => "Engines",
        InactiveCategory::Sandbox => "Sandbox configuration",
        InactiveCategory::PlaintextToken => "Plaintext registry tokens",
        InactiveCategory::Skills => "Skills",
    }
}
fn unsupported_label(item: Unsupported) -> &'static str {
    match item {
        Unsupported::WorkspaceInstructions => "Workspace instructions",
        Unsupported::Conversations => "Conversation history",
        Unsupported::Memory => "Memory",
        Unsupported::SystemPrompt => "Messenger system prompt",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn import_steps_follow_the_review_and_its_outcome() {
        use fc_dioxus::prelude::StepState;
        // Before a preview, only the source can be opened.
        assert_eq!(Part::Source.state(false, None), StepState::Upcoming);
        assert!(Part::Source.reachable(false, None, false));
        assert!(!Part::Choose.reachable(false, None, false));
        assert!(!Part::Done.reachable(false, None, false));
        // A preview finishes the source and opens the choice.
        assert_eq!(Part::Source.state(true, None), StepState::Complete);
        assert_eq!(Part::Choose.state(true, None), StepState::Upcoming);
        assert!(Part::Choose.reachable(true, None, false));
        // While the gateway applies it, no step can be opened: going back to
        // the source would drop the review waiting for the answer.
        for part in Part::ALL {
            assert!(!part.reachable(true, None, true), "{part:?}");
        }
        // Applying finishes the choice; a refusal marks the import step.
        assert_eq!(Part::Choose.state(true, Some(false)), StepState::Complete);
        assert_eq!(Part::Done.state(true, Some(false)), StepState::Failed);
        assert_eq!(Part::Done.state(true, Some(true)), StepState::Complete);
        assert!(Part::Done.reachable(true, Some(true), false));
    }

    #[test]
    fn unexpected_replies_preserve_failure_instead_of_claiming_an_import() {
        assert_eq!(
            reviewed(Reply::Ok, Tool::RustyClaw).unwrap_err().kind,
            ErrorKind::Protocol
        );
        assert_eq!(applied(Reply::Ok).unwrap_err().kind, ErrorKind::Protocol);
        let failure = ErrorReport::new(ErrorKind::Conflict, "Source changed");
        assert_eq!(applied(Reply::Error(failure.clone())).unwrap_err(), failure);
    }
    #[test]
    fn an_unversioned_development_review_never_reaches_the_view() {
        let secret = uuid::Uuid::new_v4().to_string();
        let review = Review {
            version: 0,
            id: uuid::Uuid::new_v4(),
            settings_revision: 0,
            preview: Preview {
                version: PREVIEW_VERSION,
                tool: Tool::RustyClaw,
                source: secret.clone().into(),
                config_sha256: None,
                vault: None,
                providers: vec![],
                messengers: vec![],
                inactive: vec![],
                unsupported: vec![],
                personality: None,
            },
        };
        let failure = reviewed(
            Reply::ImportPreview(Box::new(review.clone())),
            Tool::RustyClaw,
        )
        .unwrap_err();
        assert_eq!(failure.kind, ErrorKind::Protocol);
        assert!(!format!("{failure:?}").contains(&secret));
        assert!(failure.message.contains("Update the gateway"));
        let mut review = review;
        review.version = REVIEW_VERSION;
        assert!(
            reviewed(
                Reply::ImportPreview(Box::new(review.clone())),
                Tool::ClaudeCode
            )
            .is_err()
        );
        assert!(reviewed(Reply::ImportPreview(Box::new(review)), Tool::RustyClaw).is_ok());
    }
    #[tokio::test]
    async fn confirmation_refreshes_shared_state_and_keeps_a_partial_receipt_error() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let refreshed = AtomicBool::new(false);
        let value = Applied {
            receipt: Receipt {
                version: PREVIEW_VERSION,
                id: uuid::Uuid::new_v4(),
                tool: Tool::RustyClaw,
                source: "/source".into(),
                config_sha256: None,
                applied_at: 0,
                providers_added: vec![uuid::Uuid::new_v4()],
                messengers_added: vec![],
                vault_imported: false,
            },
            receipt_error: Some(ErrorReport::new(ErrorKind::Storage, "Receipt write failed")),
        };
        let confirmed =
            finish_application(Ok(Reply::ImportApplied(Box::new(value.clone()))), async {
                refreshed.store(true, Ordering::SeqCst);
            })
            .await
            .unwrap();
        assert!(refreshed.load(Ordering::SeqCst));
        assert_eq!(confirmed, value);
        refreshed.store(false, Ordering::SeqCst);
        assert!(
            finish_application(Ok(Reply::Ok), async {
                refreshed.store(true, Ordering::SeqCst);
            })
            .await
            .is_err()
        );
        assert!(!refreshed.load(Ordering::SeqCst));
    }
}
