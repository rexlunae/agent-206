//! User-only metadata and API-key entry, through the private broker session.
use super::*;
use a206_vault_channel::{
    AccessPolicy, CREDENTIALS_SCHEMA_VERSION, CredentialKind, CredentialOrigin, CredentialPage,
    MAX_CREDENTIAL_PAGE,
};
use zeroize::Zeroize;

pub(super) struct KeyInput {
    name: String,
    label: String,
    destinations: Vec<String>,
    value: WireSecret,
}
#[derive(Clone, PartialEq)]
pub(super) struct DestinationDraft {
    pub(super) name: String,
    pub(super) origins: String,
}
pub(super) fn destination_failure_title(error: &VaultError) -> &'static str {
    if error.report.kind == a206_core::ErrorKind::InvalidRequest {
        "Destinations rejected; correct the origins and retry"
    } else {
        "Destination change not confirmed; cancel the edit and refresh credentials before retrying"
    }
}
impl Panel {
    pub(super) fn read_credentials(mut self, after: Option<String>) {
        if *self.busy.peek() {
            return;
        }
        // Background metadata reads must preserve setup/import outcomes.
        self.busy.set(true);
        self.credential_read_failure.set(None);
        spawn(async move {
            let result = self
                .session()
                .call(Request::CredentialPage {
                    version: CREDENTIALS_SCHEMA_VERSION,
                    after,
                    limit: MAX_CREDENTIAL_PAGE,
                })
                .await;
            match result {
                Ok(Reply::CredentialPage(page)) if valid_page(&page) => {
                    self.credential_page.set(Some(page))
                }
                Ok(_) => self.credential_read_failure.set(Some(failure(
                    "vault_credentials",
                    "Could not read credentials",
                    &unexpected(),
                ))),
                Err(error) => self.credential_read_failure.set(Some(failure(
                    "vault_credentials",
                    "Could not read credentials",
                    &error,
                ))),
            }
            self.finish().await;
        });
    }
    pub(super) fn add_key(mut self, input: KeyInput, onsaved: Option<EventHandler<String>>) {
        if !self.begin() {
            return;
        }
        self.credential_failure.set(None);
        spawn(async move {
            let name = input.name.clone();
            let mut saved = false;
            match self
                .session()
                .call(Request::AddApiKey {
                    version: CREDENTIALS_SCHEMA_VERSION,
                    name: input.name,
                    label: input.label,
                    destinations: input.destinations,
                    value: input.value,
                })
                .await
            {
                Ok(Reply::Ok) => {
                    self.key_editor.set(false);
                    self.notice
                        .set(Some("API key saved. Each agent use requires approval."));
                    self.credential_page.set(None);
                    saved = true;
                }
                Ok(_) => self.credential_failure.set(Some(failure(
                    "vault_add_key",
                    "API key save was not confirmed; refresh credentials before retrying",
                    &unexpected(),
                ))),
                Err(error) => {
                    if broker_refused(&error, BrokerError::StepUpRequired) {
                        self.flow.set(Flow::StepUp(Task::AddCredential));
                    }
                    self.credential_failure.set(Some(failure(
                        "vault_add_key",
                        save_failure_title(&error),
                        &error,
                    )));
                }
            }
            self.finish().await;
            if saved && let Some(onsaved) = onsaved {
                onsaved.call(name);
            }
        });
    }
}
fn save_failure_title(error: &VaultError) -> &'static str {
    if error.code == BrokerError::StepUpRequired
        || matches!(
            error.report.kind,
            a206_core::ErrorKind::InvalidRequest
                | a206_core::ErrorKind::Conflict
                | a206_core::ErrorKind::PermissionDenied
        )
    {
        "API key was not saved. Correct the fields and re-enter the key."
    } else {
        "Could not confirm API key save; refresh credentials before retrying"
    }
}
fn valid_page(page: &CredentialPage) -> bool {
    page.version == CREDENTIALS_SCHEMA_VERSION
        && page.entries.len() <= usize::from(MAX_CREDENTIAL_PAGE)
        && page.total >= page.entries.len()
        && a206_protocol::encode(page)
            .is_ok_and(|bytes| bytes.len() <= a206_vault_channel::MAX_CREDENTIAL_PAGE_BYTES)
        && page.entries.windows(2).all(|pair| pair[0].0 < pair[1].0)
        && page
            .next
            .as_ref()
            .is_none_or(|next| page.entries.last().is_some_and(|(name, _)| name == next))
        && (page.origins.is_empty() || page.origins.len() == page.entries.len())
        && page.origins.iter().all(CredentialOrigin::valid)
}
/// Who owns a credential and which agent stored it, when an agent did
/// either (AUTH-091, AUTH-100); `None` for the user's own entries.
fn origin(origin: &CredentialOrigin) -> Option<String> {
    let owner = origin
        .owner
        .as_ref()
        .map(|agent| format!("Owned by agent {agent}"));
    let stored = origin
        .stored_by
        .as_ref()
        .map(|agent| format!("Stored by agent {agent} from a value it obtained"));
    match (owner, stored) {
        (Some(owner), Some(stored)) => Some(format!("{owner}. {stored}.")),
        (Some(line), None) | (None, Some(line)) => Some(format!("{line}.")),
        (None, None) => None,
    }
}
fn policy(policy: &AccessPolicy) -> String {
    match policy {
        AccessPolicy::Always => "No per-use condition".into(),
        AccessPolicy::WithApproval => "Approval per use".into(),
        AccessPolicy::WithAuth => "Fresh authentication".into(),
        AccessPolicy::SkillOnly(scopes) if scopes.is_empty() => "Locked: no skills".into(),
        AccessPolicy::TriggerOnly(scopes) if scopes.is_empty() => "Locked: no triggers".into(),
        AccessPolicy::SkillOnly(scopes) => format!("Skills: {scopes:?}"),
        AccessPolicy::TriggerOnly(scopes) => format!("Triggers: {scopes:?}"),
    }
}
fn kind(kind: CredentialKind) -> &'static str {
    match kind {
        CredentialKind::ApiKey => "API key",
        CredentialKind::HttpPasskey => "HTTP passkey",
        CredentialKind::UsernamePassword => "Login",
        CredentialKind::SshKey => "SSH key",
        CredentialKind::Token => "Token",
        CredentialKind::FormAutofill => "Form autofill",
        CredentialKind::PaymentMethod => "Payment method",
        CredentialKind::SecureNote => "Secure note",
        CredentialKind::Other => "Other",
    }
}
fn usable_for_provider(meta: &a206_vault_channel::CredentialMeta, provider: &ProviderKey) -> bool {
    !meta.disabled
        && matches!(meta.kind, CredentialKind::ApiKey | CredentialKind::Token)
        && meta.destinations.contains(&provider.origin)
}
#[component]
pub(super) fn Credentials(
    panel: Panel,
    #[props(default)] provider: Option<ProviderKey>,
    #[props(default)] onselect: Option<EventHandler<String>>,
    onread: EventHandler<Option<String>>,
    onadd: EventHandler<KeyInput>,
    onchange: EventHandler<(String, bool)>,
    ondestinations: EventHandler<(String, Vec<String>)>,
) -> Element {
    let mut editing = panel.destination_editor;
    let mut deleting = panel.delete_credential;
    let editor_origins =
        use_memo(move || editing().map_or_else(String::new, |draft| draft.origins));
    let busy = (panel.busy)();
    let page = (panel.credential_page)();
    let failed = (panel.credential_read_failure)().is_some();
    use_effect(move || {
        if !(panel.busy)()
            && (panel.credential_page)().is_none()
            && (panel.credential_read_failure)().is_none()
        {
            onread.call(None);
        }
    });
    let changing = busy
        || (panel.flow)() != Flow::Idle
        || (panel.key_editor)()
        || editing().is_some()
        || deleting().is_some()
        || (panel.policy_editor)().is_some()
        || (panel.agent_list)().is_some();
    let available = Availability::enabled_when(!changing);
    let rows = page
        .as_ref()
        .map(|page| {
            page.entries
                .iter()
                .enumerate()
                .map(|(at, (name, meta))| (name, meta, page.origins.get(at).and_then(origin)))
                .map(|(name, meta, origin)| TableRow {
                    key: name.clone(),
                    selected: false,
                    cells: vec![
                        TableCell::rich(
                            name,
                            rsx! {
                                strong { "{meta.label}" } br {} code { "{name}" }
                                if let Some(origin) = origin {
                                    br {}
                                    Text { tag: HtmlTag::Span, tone: TextTone::Muted, "{origin}" }
                                }
                            },
                        ),
                        TableCell::text(kind(meta.kind)),
                        TableCell::rich(name, rsx! { Text { tag: HtmlTag::Span, prewrap: true, break_anywhere: true, "{policy(&meta.policy)}" } }),
                        TableCell::text(if meta.destinations.is_empty() {
                            "No permitted destinations".into()
                        } else {
                            meta.destinations.join(", ")
                        }),
                        TableCell::text(if meta.disabled { "Disabled" } else { "Enabled" }),
                        TableCell::rich(name, rsx! {
                            if provider.as_ref().is_some_and(|p| usable_for_provider(meta, p))
                                && let Some(onselect) = onselect {
                                Button { variant: ButtonVariant::Secondary, availability: available.clone(),
                                    onclick: { let name = name.clone(); move |_| onselect.call(name.clone()) },
                                    "Use {meta.label} for this connection"
                                }
                            }
                            CredentialStateAction {
                                name: name.clone(), label: meta.label.clone(), disabled: meta.disabled,
                                busy: changing, onrequest: onchange,
                            }
                            Button {
                                variant: ButtonVariant::Ghost,
                                availability: Availability::enabled_when(!changing),
                                onclick: {
                                    let name = name.clone();
                                    let destinations = meta.destinations.clone();
                                    move |_| editing.set(Some(DestinationDraft { name: name.clone(), origins: destinations.join(" ") }))
                                },
                                "Edit destinations for {meta.label}"
                            }
                            Button { variant: ButtonVariant::Ghost,
                                availability: Availability::enabled_when(!changing),
                                onclick: {
                                    let name = name.clone();
                                    let policy = meta.policy.clone();
                                    move |_| panel.policy_editor.set(Some(super::credential_policy::PolicyDraft::new(name.clone(), policy.clone())))
                                }, "Edit policy for {meta.label}"
                            }
                            Button { variant: ButtonVariant::Ghost, availability: available.clone(),
                                onclick: {
                                    let (name, label) = (name.clone(), meta.label.clone());
                                    move |_| panel.read_agent_list(name.clone(), label.clone())
                                }, "Agents for {meta.label}"
                            }
                            Button { variant: ButtonVariant::Ghost, availability: available.clone(),
                                onclick: { let name = name.clone(); move |_| deleting.set(Some(name.clone())) },
                                "Delete {meta.label}"
                            }
                        }),
                    ],
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    rsx! { Card { variant: CardVariant::Elevated,
        CardHeader { CardTitle { "Credentials" }
            if let Some(page) = &page { Badge { "{page.total}" } }
        }
        CardBody {
            Text { tone: TextTone::Muted, "Values are never displayed. Agent access, destination restrictions and per-use policies all apply." }
            if let Some(page) = &page {
                Table { caption: rsx! { "Stored credential policies" }, compact: true, busy,
                    columns: vec![TableColumn::new("Credential").row_header(), TableColumn::new("Kind"), TableColumn::new("Policy"), TableColumn::new("Destinations"), TableColumn::new("Status"), TableColumn::new("Action")], rows,
                    empty: rsx! { "No typed credentials on this page." },
                }
                if page.legacy_count > 0 { p { "{page.legacy_count} legacy entries are available through the trusted local CLI." } }
            }
            if (panel.key_editor)() {
                KeyForm { busy, provider: provider.clone(), needs_auth: !(panel.status)().is_some_and(|s| s.step_up_active) || (panel.flow)() != Flow::Idle,
                    onadd, oncancel: move |_| panel.key_editor.set(false), onauthenticate: move |_| panel.start(Task::AddCredential) }
            }
            if let Some(draft) = editing() {
                DestinationForm { key: "{draft.name}", name: draft.name, origins: ReadSignal::from(editor_origins), busy: busy || (panel.flow)() != Flow::Idle,
                    oninput: move |origins| { if let Some(draft) = editing.write().as_mut() { draft.origins = origins; } },
                    onsave: ondestinations,
                    oncancel: move |_| editing.set(None),
                }
            }
            if (panel.policy_editor)().is_some() {
                super::credential_policy::PolicyForm { draft: panel.policy_editor, busy: busy || (panel.flow)() != Flow::Idle,
                    onsave: move |(name, policy)| panel.start(Task::SetCredentialPolicy { name, policy }),
                    oncancel: move |_| panel.policy_editor.set(None),
                }
            }
            if (panel.agent_list)().is_some() {
                super::agent_lists::AgentListForm { draft: panel.agent_list, busy: busy || (panel.flow)() != Flow::Idle,
                    onsave: move |task| panel.start(task),
                    oncancel: move |_| panel.agent_list.set(None),
                }
            }
            if let Some(name) = deleting() {
                DeleteConfirmation { name, busy: busy || (panel.flow)() != Flow::Idle,
                    ondelete: move |name| panel.start(Task::DeleteCredential { name }),
                    oncancel: move |_| deleting.set(None),
                }
            }
        }
        CardFooter {
            CredentialPaging { unavailable: busy || (panel.flow)() != Flow::Idle || (panel.key_editor)(), editing: editing().is_some() || (panel.policy_editor)().is_some() || (panel.agent_list)().is_some() || deleting().is_some(), failed,
                next: page.as_ref().and_then(|p| p.next.clone()), onread }
            if page.is_some() && !(panel.key_editor)() && editing().is_none() && (panel.policy_editor)().is_none() && (panel.agent_list)().is_none() && deleting().is_none() {
                Button { variant: ButtonVariant::Secondary, availability: available, onclick: move |_| panel.start(Task::AddCredential), "Add API key" }
            }
        }
    } }
}

#[component]
fn DeleteConfirmation(
    name: String,
    busy: bool,
    ondelete: EventHandler<String>,
    oncancel: EventHandler<()>,
) -> Element {
    let available = Availability::enabled_when(!busy);
    rsx! {
        h3 { "Delete this credential?" }
        Text { tag: HtmlTag::Code, prewrap: true, break_anywhere: true, "{name:?}" }
        p { "Permanently removes this stored credential and its restrictions. This cannot be undone here. Applications using it may stop working; other credentials and global agent access are unchanged." }
        Button { variant: ButtonVariant::Primary, availability: available.clone(), onclick: move |_| ondelete.call(name.clone()), "Delete credential permanently" }
        Button { variant: ButtonVariant::Ghost, availability: available, onclick: move |_| oncancel.call(()), "Keep credential" }
    }
}

#[component]
fn CredentialPaging(
    unavailable: bool,
    editing: bool,
    failed: bool,
    next: Option<String>,
    onread: EventHandler<Option<String>>,
) -> Element {
    let available = Availability::enabled_when(!(unavailable || editing));
    rsx! {
        Button { variant: ButtonVariant::Ghost, availability: available.clone(), onclick: move |_| onread.call(None), if failed { "Retry credentials" } else { "Refresh credentials" } }
        if let Some(next) = next {
            Button { variant: ButtonVariant::Ghost, availability: available, onclick: move |_| onread.call(Some(next.clone())), "Next page" }
        }
    }
}

#[component]
fn DestinationForm(
    name: String,
    origins: ReadSignal<String>,
    busy: bool,
    oninput: EventHandler<String>,
    onsave: EventHandler<(String, Vec<String>)>,
    oncancel: EventHandler<()>,
) -> Element {
    let available = Availability::enabled_when(!busy);
    // Its own group: Enter in the field saves the destinations (keyboard.js).
    rsx! { Stack { "data-a206-default-scope": "true",
        h3 { "Edit permitted destinations" }
        code { "{name}" }
        Field { label: rsx! { "New permitted destinations" },
            hint: rsx! { "Replaces the complete destination list. Separate exact origins with spaces, without paths, queries or fragments. Leave empty to prevent brokered use. Policy and enabled state stay unchanged." },
            Input { availability: available.clone(), value: origins, oninput }
        }
        Button { variant: ButtonVariant::Primary, availability: available.clone(),
            onclick: move |_| onsave.call((name.clone(), origins.read().split_whitespace().map(str::to_owned).collect())),
            "Save destinations"
        }
        Button { variant: ButtonVariant::Ghost, availability: available, onclick: move |_| oncancel.call(()), "Cancel destinations" }
    } }
}

#[component]
fn CredentialStateAction(
    name: String,
    label: String,
    disabled: bool,
    busy: bool,
    onrequest: EventHandler<(String, bool)>,
) -> Element {
    rsx! {
        Button {
            variant: ButtonVariant::Ghost,
            availability: Availability::enabled_when(!busy),
            onclick: move |_| onrequest.call((name.clone(), !disabled)),
            if disabled { "Enable {label}" } else { "Disable {label}" }
        }
    }
}
#[component]
fn SecretInput(mut value: Signal<String>, generation: u64, disabled: bool) -> Element {
    let id = use_id();
    let hint = format!("{id}-hint");
    rsx! {
        Field { label: rsx! { "API key" }, control: id.clone(), hint: rsx! { "Cleared after every submit. Re-enter it after correcting an error. Saved with approval required for every agent use." },
            // The toolkit's controlled Input renders its value as an attribute.
            input { key: "{generation}", class: InputLook::default().class(), id: "{id}", aria_describedby: "{hint}", r#type: "password", autocomplete: "off", disabled,
                oninput: move |event| { let mut buffer = value.write(); buffer.zeroize(); *buffer = event.value(); }
            }
        }
    }
}

#[component]
fn KeyForm(
    busy: bool,
    needs_auth: bool,
    #[props(default)] provider: Option<ProviderKey>,
    onadd: EventHandler<KeyInput>,
    oncancel: EventHandler<()>,
    onauthenticate: EventHandler<()>,
) -> Element {
    let mut name = use_signal(|| {
        provider
            .as_ref()
            .map(|_| format!("provider-{}", uuid::Uuid::new_v4()))
            .unwrap_or_default()
    });
    let mut label = use_signal(|| {
        provider
            .as_ref()
            .map(|p| format!("{} API key", p.label))
            .unwrap_or_default()
    });
    let mut origins = use_signal(|| {
        provider
            .as_ref()
            .map(|p| p.origin.clone())
            .unwrap_or_default()
    });
    let mut value = use_signal(String::new);
    let mut generation = use_signal(|| 0_u64);
    // Clear the input buffer on cancellation, lock or navigation as well as
    // submission. The form never retains a key for an authentication retry.
    use_drop(move || {
        if let Ok(mut buffer) = value.try_write() {
            buffer.zeroize();
        }
        // A disposed signal is already gone; no input buffer remains to clear.
    });
    let availability = Availability::enabled_when(!(busy || needs_auth));
    let ready = !busy
        && !needs_auth
        && !name.read().trim().is_empty()
        && !label.read().trim().is_empty()
        && !value.read().is_empty();
    // Its own group, so Enter in its fields saves the key (keyboard.js) and
    // never the form around it.
    rsx! { Stack { "data-a206-default-scope": "true",
        if provider.is_none() {
            Field { label: rsx! { "Credential name" }, hint: rsx! { "A unique vault identifier. Existing credentials cannot be replaced here." },
                Input { availability: availability.clone(), value: ReadSignal::from(name), oninput: move |v| name.set(v) }
            }
            Field { label: rsx! { "Label" }, Input { availability: availability.clone(), value: ReadSignal::from(label), oninput: move |v| label.set(v) } }
        }
        if let Some(provider) = &provider {
            p { "Permitted destination: " code { "{provider.origin}" } }
            Text { tone: TextTone::Muted, "Change access policy or destinations later in Security." }
        } else {
            Field { label: rsx! { "Permitted origins" }, hint: rsx! { "Separate exact HTTPS origins with spaces. No paths or queries. Leave empty to prevent brokered use." },
                Input { availability: availability.clone(), value: ReadSignal::from(origins), oninput: move |v| origins.set(v) }
            }
        }
        SecretInput { value, generation: generation(), disabled: busy || needs_auth }
        if needs_auth { Button { variant: ButtonVariant::Secondary, availability: Availability::enabled_when(!busy), onclick: move |_| onauthenticate.call(()), "Authenticate to continue" } }
        Button { variant: ButtonVariant::Primary, availability: Availability::enabled_when(ready),
            onclick: move |_| {
                let input = KeyInput { name: name(), label: label(), destinations: origins.read().split_whitespace().map(str::to_owned).collect(), value: WireSecret::new(take(value)) };
                generation += 1;
                onadd.call(input);
            }, "Save API key" }
        Button { variant: ButtonVariant::Ghost, onclick: move |_| { value.write().zeroize(); oncancel.call(()); }, "Cancel API key" }
    } }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn key_value_is_never_rendered_as_an_attribute() {
        fn root(secret: String) -> Element {
            let value = use_signal(|| secret.clone());
            rsx! { SecretInput { value, generation: 0, disabled: false } }
        }
        let secret = uuid::Uuid::new_v4().to_string();
        let mut dom = VirtualDom::new_with_props(root, secret.clone());
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("type=\"password\""), "{html}");
        assert!(!html.contains(&secret), "{html}");
        assert!(!html.contains(" value="), "{html}");
        assert!(html.contains("aria-describedby="), "{html}");
    }

    #[test]
    fn provider_selection_requires_an_enabled_key_bound_to_the_exact_origin() {
        let provider = ProviderKey {
            label: uuid::Uuid::new_v4().to_string(),
            origin: "https://example.invalid".into(),
        };
        let mut meta = a206_vault_channel::CredentialMeta {
            label: uuid::Uuid::new_v4().to_string(),
            kind: CredentialKind::ApiKey,
            policy: AccessPolicy::WithApproval,
            description: None,
            disabled: false,
            destinations: vec![provider.origin.clone()],
        };
        assert!(usable_for_provider(&meta, &provider));
        meta.kind = CredentialKind::Token;
        assert!(usable_for_provider(&meta, &provider));
        meta.disabled = true;
        assert!(!usable_for_provider(&meta, &provider));
        meta.disabled = false;
        meta.kind = CredentialKind::SecureNote;
        assert!(!usable_for_provider(&meta, &provider));
        meta.kind = CredentialKind::ApiKey;
        meta.destinations = vec!["https://other.example.invalid".into()];
        assert!(!usable_for_provider(&meta, &provider));
    }

    #[test]
    fn provider_key_entry_fixes_destination_and_requires_authentication() {
        fn root(provider: ProviderKey) -> Element {
            rsx! { KeyForm { busy: false, needs_auth: true, provider: Some(provider), onadd: move |_| {}, oncancel: move |_| {}, onauthenticate: move |_| {} } }
        }
        let origin = "https://example.invalid".to_owned();
        let mut dom = VirtualDom::new_with_props(
            root,
            ProviderKey {
                label: uuid::Uuid::new_v4().to_string(),
                origin: origin.clone(),
            },
        );
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains(&origin), "{html}");
        assert!(html.contains("Authenticate to continue"), "{html}");
        assert!(!html.contains("Permitted origins"), "{html}");
        assert!(!html.contains("Credential name"), "{html}");
        assert!(html.contains(" disabled=true"), "{html}");
    }
    #[test]
    fn deletion_confirmation_names_exact_target_and_disables_both_actions_while_busy() {
        fn root((name, busy): (String, bool)) -> Element {
            rsx! { DeleteConfirmation { name, busy, ondelete: move |_| {}, oncancel: move |_| {} } }
        }
        let name = format!("  {}  ", uuid::Uuid::new_v4());
        for busy in [false, true] {
            let mut dom = VirtualDom::new_with_props(root, (name.clone(), busy));
            dom.rebuild_in_place();
            let html = dioxus_ssr::render(&dom);
            assert!(html.contains(&name), "{html}");
            assert!(
                html.contains("Delete credential permanently") && html.contains("Keep credential"),
                "{html}"
            );
            assert_eq!(
                html.matches(" disabled=true").count(),
                if busy { 2 } else { 0 },
                "{html}"
            );
        }
    }
    #[test]
    fn scoped_policy_labels_quote_exact_identifiers_including_whitespace() {
        let identifier = format!("  {}  ", uuid::Uuid::new_v4());
        for policy_value in [
            AccessPolicy::SkillOnly(vec![identifier.clone()]),
            AccessPolicy::TriggerOnly(vec![identifier.clone()]),
        ] {
            assert!(policy(&policy_value).contains(&format!("{identifier:?}")));
        }
    }
    #[test]
    fn invalid_destinations_and_uncertain_writes_offer_different_recovery() {
        let error = |kind| VaultError {
            code: BrokerError::Other,
            report: ErrorReport::new(kind, "Not confirmed"),
        };
        assert!(
            destination_failure_title(&error(a206_core::ErrorKind::InvalidRequest))
                .contains("correct the origins")
        );
        for kind in [
            a206_core::ErrorKind::Unavailable,
            a206_core::ErrorKind::Protocol,
            a206_core::ErrorKind::Storage,
        ] {
            assert!(
                destination_failure_title(&error(kind)).contains("cancel the edit and refresh")
            );
        }
    }
    #[test]
    fn paging_waits_for_a_draft_to_be_saved_or_cancelled() {
        fn root((unavailable, editing): (bool, bool)) -> Element {
            rsx! { CredentialPaging { unavailable, editing, failed: false, next: Some(uuid::Uuid::new_v4().to_string()), onread: move |_| {} } }
        }
        for unavailable in [false, true] {
            for editing in [false, true] {
                let mut dom = VirtualDom::new_with_props(root, (unavailable, editing));
                dom.rebuild_in_place();
                let html = dioxus_ssr::render(&dom);
                assert!(
                    html.contains("Refresh credentials") && html.contains("Next page"),
                    "{html}"
                );
                assert_eq!(
                    html.matches(" disabled=true").count(),
                    if unavailable || editing { 2 } else { 0 },
                    "{html}"
                );
            }
        }
    }
    #[test]
    fn destination_editor_shows_current_origins_and_disables_controls_while_busy() {
        fn root((name, busy): (String, bool)) -> Element {
            let origins = use_signal(|| {
                "https://one.example.invalid ssh://two.example.invalid:22".to_string()
            });
            rsx! { DestinationForm {
                name, origins, busy, oninput: move |_| {},
                onsave: move |_| {}, oncancel: move |_| {},
            } }
        }
        let name = uuid::Uuid::new_v4().to_string();
        for busy in [false, true] {
            let mut dom = VirtualDom::new_with_props(root, (name.clone(), busy));
            dom.rebuild_in_place();
            let html = dioxus_ssr::render(&dom);
            assert!(html.contains(&name), "{html}");
            assert!(
                html.contains("https://one.example.invalid ssh://two.example.invalid:22"),
                "{html}"
            );
            assert_eq!(
                html.matches(" disabled=true").count(),
                if busy { 3 } else { 0 },
                "{html}"
            );
        }
    }
    #[test]
    fn credential_state_actions_name_the_credential_and_disable_while_busy() {
        fn root((disabled, busy, label): (bool, bool, String)) -> Element {
            rsx! { CredentialStateAction { name: "metadata-key".to_string(), label, disabled, busy, onrequest: move |_| {} } }
        }
        let label = uuid::Uuid::new_v4().to_string();
        for disabled in [false, true] {
            for busy in [false, true] {
                let mut dom = VirtualDom::new_with_props(root, (disabled, busy, label.clone()));
                dom.rebuild_in_place();
                let html = dioxus_ssr::render(&dom);
                let action = if disabled { "Enable" } else { "Disable" };
                assert!(html.contains(&format!("{action} {label}")), "{html}");
                assert_eq!(html.contains(" disabled=true"), busy, "{html}");
            }
        }
    }
    #[test]
    fn confirmed_rejections_and_uncertain_saves_have_different_recovery() {
        for kind in [
            a206_core::ErrorKind::InvalidRequest,
            a206_core::ErrorKind::Conflict,
            a206_core::ErrorKind::PermissionDenied,
        ] {
            let error = VaultError {
                code: BrokerError::Other,
                report: ErrorReport::new(kind, "Rejected"),
            };
            assert!(save_failure_title(&error).contains("Correct the fields"));
        }
        for kind in [
            a206_core::ErrorKind::Protocol,
            a206_core::ErrorKind::Unavailable,
            a206_core::ErrorKind::Storage,
        ] {
            let error = VaultError {
                code: BrokerError::Other,
                report: ErrorReport::new(kind, "Unconfirmed"),
            };
            assert!(save_failure_title(&error).contains("refresh credentials"));
        }
        let error = VaultError {
            code: BrokerError::StepUpRequired,
            report: ErrorReport::new(a206_core::ErrorKind::Other, "Authentication required"),
        };
        assert!(save_failure_title(&error).contains("re-enter the key"));
    }
    #[test]
    fn pages_reject_unknown_schema_bad_order_and_fabricated_cursors() {
        let mut page = CredentialPage {
            version: CREDENTIALS_SCHEMA_VERSION,
            entries: vec![],
            next: None,
            total: 0,
            legacy_count: 0,
            origins: vec![],
        };
        assert!(valid_page(&page));
        page.next = Some(uuid::Uuid::new_v4().to_string());
        assert!(!valid_page(&page));
        page.next = None;
        page.version += 1;
        assert!(!valid_page(&page));
        page.version = CREDENTIALS_SCHEMA_VERSION;
        let meta = a206_vault_channel::CredentialMeta {
            label: uuid::Uuid::new_v4().to_string(),
            kind: CredentialKind::ApiKey,
            policy: AccessPolicy::WithApproval,
            description: None,
            disabled: false,
            destinations: vec![],
        };
        let first = format!("a-{}", uuid::Uuid::new_v4());
        let last = format!("z-{}", uuid::Uuid::new_v4());
        page.total = 2;
        page.entries = vec![(last.clone(), meta.clone()), (first.clone(), meta.clone())];
        assert!(!valid_page(&page));
        page.entries = vec![(first.clone(), meta.clone()), (last.clone(), meta)];
        assert!(valid_page(&page));
        page.next = Some(first);
        assert!(!valid_page(&page));
        page.next = Some(last);
        assert!(valid_page(&page));
        // Origins, when sent, are one per entry and name only agent IDs.
        page.origins = vec![CredentialOrigin::default()];
        assert!(!valid_page(&page));
        page.origins.push(CredentialOrigin {
            owner: Some("keeper".into()),
            stored_by: None,
        });
        assert!(valid_page(&page));
        page.origins[1].stored_by = Some("Not An Agent".into());
        assert!(!valid_page(&page));
    }
    #[test]
    fn origins_name_the_owning_and_storing_agents_only() {
        assert_eq!(origin(&CredentialOrigin::default()), None);
        let (owner, storer) = ("keeper".to_owned(), "boss".to_owned());
        let owned = CredentialOrigin {
            owner: Some(owner.clone()),
            stored_by: None,
        };
        assert_eq!(origin(&owned).as_deref(), Some("Owned by agent keeper."));
        let stored = CredentialOrigin {
            owner: Some(owner),
            stored_by: Some(storer),
        };
        assert_eq!(
            origin(&stored).as_deref(),
            Some("Owned by agent keeper. Stored by agent boss from a value it obtained.")
        );
    }
    #[test]
    fn empty_scopes_are_shown_locked_and_always_keeps_other_restrictions() {
        assert_eq!(
            policy(&AccessPolicy::SkillOnly(vec![])),
            "Locked: no skills"
        );
        assert_eq!(
            policy(&AccessPolicy::TriggerOnly(vec![])),
            "Locked: no triggers"
        );
        assert_eq!(policy(&AccessPolicy::Always), "No per-use condition");
        let name = uuid::Uuid::new_v4().to_string();
        assert!(policy(&AccessPolicy::SkillOnly(vec![name.clone()])).contains(&name));
    }
}
