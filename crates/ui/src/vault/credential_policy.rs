//! Nonsecret policy drafts. The broker, never this editor, authorizes a use.
use super::*;
use a206_vault_channel::AccessPolicy;
use a206_vault_channel::panel::{PolicyDraft, PolicyKind};

/// How a choice of rule is told apart in its select.
fn key(kind: PolicyKind) -> &'static str {
    match kind {
        PolicyKind::Always => "always",
        PolicyKind::Approval => "approval",
        PolicyKind::Auth => "auth",
        PolicyKind::Skills => "skills",
        PolicyKind::Triggers => "triggers",
    }
}
fn parse(chosen: &str) -> Option<PolicyKind> {
    PolicyKind::ALL
        .into_iter()
        .find(|kind| key(*kind) == chosen)
}
/// The policy of the credential `name`, being changed.
#[derive(Clone, PartialEq)]
pub(super) struct NamedPolicy {
    pub(super) name: String,
    draft: PolicyDraft,
}
impl NamedPolicy {
    pub(super) fn new(name: String, policy: AccessPolicy) -> Self {
        let draft = PolicyDraft::new(policy);
        Self { name, draft }
    }
}
/// The identifiers the draft lists, to change.
fn scopes_mut(draft: &mut Option<NamedPolicy>) -> Option<&mut Vec<String>> {
    draft.as_mut()?.draft.scopes_mut()
}

#[component]
pub(super) fn PolicyForm(
    mut draft: Signal<Option<NamedPolicy>>,
    busy: bool,
    onsave: EventHandler<(String, AccessPolicy)>,
    oncancel: EventHandler<()>,
) -> Element {
    let selected = use_memo(move || draft().map(|d| key(d.draft.kind).to_owned()));
    let Some(current) = draft() else {
        return rsx! {};
    };
    let available = Availability::enabled_when(!busy);
    let NamedPolicy {
        name,
        draft: policy,
    } = current;
    let kind = key(policy.kind);
    let listed = policy.scopes().map(Vec::len);
    let oversized = policy.is_oversized();
    rsx! {
        h3 { "Edit credential policy" }
        Text { tag: HtmlTag::Code, prewrap: true, break_anywhere: true, "{name:?}" }
        Text { tone: TextTone::Muted, "Changes only the condition for agent use. Global agent access, enabled state and permitted destinations still apply. Saving a policy does not approve any use or authenticate an agent." }
        Field { label: rsx! { "New policy" },
            Select { label: name!("New policy"), value: ReadSignal::from(selected), availability: available.clone(),
                options: PolicyKind::ALL.into_iter().map(|kind| SelectChoice::new(key(kind), kind.label())).collect(),
                onchange: move |chosen: String| {
                    if let Some(kind) = parse(&chosen)
                        && let Some(draft) = draft.write().as_mut() { draft.draft.kind = kind;
                    }
                }
            }
        }
        if oversized {
            p { "This stored scope list exceeds the panel's 64-identifier edit limit. Use the trusted vault CLI to edit it. Its identifiers are retained unchanged; choosing a different policy explicitly replaces this rule." }
        } else if let Some(listed) = listed {
            p { "Only the exact identifiers listed below are allowed. An empty list permits no skills or triggers. Identifiers are case-sensitive and are not trimmed or split." }
            for index in 0..listed {
                ScopeRow { key: "{kind}-{index}", draft, index, busy }
            }
            Button { variant: ButtonVariant::Secondary, availability: Availability::enabled_when(!(busy || listed >= a206_vault_channel::MAX_POLICY_SCOPES)),
                onclick: move |_| { if let Some(scopes) = scopes_mut(&mut draft.write()) { scopes.push(String::new()); } },
                "Add permitted identifier"
            }
        }
        Button { variant: ButtonVariant::Primary, availability: Availability::enabled_when(!(busy || oversized)),
            onclick: move |_| { onsave.call((name.clone(), policy.policy())); },
            "Save policy"
        }
        Button { variant: ButtonVariant::Ghost, availability: available, onclick: move |_| oncancel.call(()), "Cancel policy" }
    }
}
#[component]
pub(super) fn PolicySummary(policy: AccessPolicy) -> Element {
    let draft = PolicyDraft::new(policy);
    rsx! {
        p { "New policy: {draft.kind.label()}" }
        if let Some(scopes) = draft.scopes() {
            if scopes.is_empty() { p { "No identifiers: this policy permits no uses." } }
            for identifier in scopes { p { Text { tag: HtmlTag::Code, prewrap: true, break_anywhere: true, "{identifier:?}" } } }
        }
    }
}
#[component]
fn ScopeRow(mut draft: Signal<Option<NamedPolicy>>, index: usize, busy: bool) -> Element {
    let value = use_memo(move || {
        draft()
            .and_then(|d| d.draft.scopes()?.get(index).cloned())
            .unwrap_or_default()
    });
    let available = Availability::enabled_when(!busy);
    rsx! {
        Field { label: rsx! { "Permitted identifier {index + 1}" },
            Input { availability: available.clone(), value: ReadSignal::from(value),
                oninput: move |value| {
                    if let Some(scopes) = scopes_mut(&mut draft.write())
                        && let Some(scope) = scopes.get_mut(index) { *scope = value;
                    }
                }
            }
        }
        Button { variant: ButtonVariant::Ghost, availability: available,
            onclick: move |_| {
                if let Some(scopes) = scopes_mut(&mut draft.write())
                    && index < scopes.len() { scopes.remove(index);
                }
            }, "Remove identifier {index + 1}"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn policy_forms_keep_named_scopes_visible_and_gate_saving_while_busy() {
        fn root((name, policy, busy): (String, AccessPolicy, bool)) -> Element {
            let draft = use_signal(move || Some(NamedPolicy::new(name, policy)));
            rsx! { PolicyForm { draft, busy, onsave: move |_| {}, oncancel: move |_| {} } }
        }
        let name = uuid::Uuid::new_v4().to_string();
        let scope = format!(" {} exact scope ", uuid::Uuid::new_v4());
        for busy in [false, true] {
            let mut dom = VirtualDom::new_with_props(
                root,
                (
                    name.clone(),
                    AccessPolicy::SkillOnly(vec![scope.clone()]),
                    busy,
                ),
            );
            dom.rebuild_in_place();
            let html = dioxus_ssr::render(&dom);
            assert!(html.contains(&name) && html.contains(&scope), "{html}");
            assert!(
                html.contains("Save policy") && html.contains("Remove identifier 1"),
                "{html}"
            );
            assert_eq!(html.contains(" disabled=true"), busy, "{html}");
        }
    }
    #[test]
    fn oversized_legacy_scopes_are_retained_without_mounting_unbounded_inputs() {
        fn root(scopes: Vec<String>) -> Element {
            let draft = use_signal(move || {
                Some(NamedPolicy::new(
                    "legacy-scope-entry".into(),
                    AccessPolicy::SkillOnly(scopes),
                ))
            });
            rsx! { PolicyForm { draft, busy: false, onsave: move |_| {}, oncancel: move |_| {} } }
        }
        let scopes =
            vec![uuid::Uuid::new_v4().to_string(); a206_vault_channel::MAX_POLICY_SCOPES + 1];
        let mut dom = VirtualDom::new_with_props(root, scopes);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("Use the trusted vault CLI"), "{html}");
        assert!(!html.contains("Permitted identifier 1"), "{html}");
        assert!(html.contains(" disabled=true"), "{html}");
    }
}
