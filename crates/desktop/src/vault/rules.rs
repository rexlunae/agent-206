//! What a credential may be used for: when agents get to use it, and which
//! addresses the vault sends it to.
use super::{Ask, Credential, Vault, save};
use crate::forms::{self, Form, Saving};
use crate::ui;
use a206_core::lines;
use a206_vault_channel::panel::{PolicyDraft, PolicyKind};
use a206_vault_channel::{AccessPolicy, MAX_POLICY_SCOPES, Request};
use gpui_kit::component::input::TextareaState;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, Window, div};

pub fn open(vault: &Entity<Vault>, credential: &Credential, window: &mut Window, cx: &mut App) {
    let title = format!("Rules for {}", credential.meta.label);
    let form = cx.new(|cx| {
        let draft = PolicyDraft::new(credential.meta.policy.clone());
        let listed = |kind| {
            let mut draft = draft.clone();
            draft.kind = kind;
            lines::write(draft.scopes().map_or(&[][..], Vec::as_slice))
        };
        let (skills, triggers) = (listed(PolicyKind::Skills), listed(PolicyKind::Triggers));
        let destinations = credential.meta.destinations.clone();
        RulesForm {
            vault: vault.clone(),
            name: credential.name.clone(),
            policy: credential.meta.policy.clone(),
            fixed: draft.is_oversized().then_some(draft.kind),
            kind: draft.kind,
            skills: forms::text(skills, 2, window, cx),
            triggers: forms::text(triggers, 2, window, cx),
            to: forms::text(lines::write(&destinations), 2, window, cx),
            destinations,
            saving: Saving::default(),
        }
    });
    forms::open(title, 480., form, window, cx);
}

struct RulesForm {
    vault: Entity<Vault>,
    name: String,
    /// The policy and destinations the vault has now.
    policy: AccessPolicy,
    destinations: Vec<String>,
    /// The kind of policy whose list is longer than the vault takes from
    /// here: it can be left or replaced, not changed.
    fixed: Option<PolicyKind>,
    kind: PolicyKind,
    skills: Entity<TextareaState>,
    triggers: Entity<TextareaState>,
    to: Entity<TextareaState>,
    saving: Saving,
}

impl RulesForm {
    fn is_fixed(&self) -> bool {
        self.fixed == Some(self.kind)
    }

    /// The list the kind of policy goes by, with what it lists.
    fn listed(&self) -> Option<(&'static str, &Entity<TextareaState>)> {
        match self.kind {
            _ if self.is_fixed() => None,
            PolicyKind::Skills => Some(("Skills", &self.skills)),
            PolicyKind::Triggers => Some(("Triggers", &self.triggers)),
            PolicyKind::Always | PolicyKind::Approval | PolicyKind::Auth => None,
        }
    }

    /// The policy as written.
    fn written(&self, cx: &App) -> AccessPolicy {
        if self.is_fixed() {
            return self.policy.clone();
        }
        let mut draft = PolicyDraft::new(AccessPolicy::Always);
        draft.kind = self.kind;
        if let (Some(scopes), Some((_, field))) = (draft.scopes_mut(), self.listed()) {
            *scopes = lines::read(&forms::whole_text(field, cx));
        }
        draft.policy()
    }

    fn written_destinations(&self, cx: &App) -> Vec<String> {
        lines::read(&forms::written_text(&self.to, cx))
    }
}

impl Form for RulesForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        let changed =
            self.written(cx) != self.policy || self.written_destinations(cx) != self.destinations;
        let listed = self.listed().map(|(_, field)| forms::whole_text(field, cx));
        let count = listed.map_or(0, |text| lines::read(&text).len());
        forms::lacking([
            (changed, "a change"),
            (count <= MAX_POLICY_SCOPES, "a shorter list"),
        ])
    }

    /// The vault takes one change at a time: what it took is remembered, so
    /// that a refusal of the second leaves only that to send again.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let vault = self.vault.clone();
        let (name, policy) = (self.name.clone(), self.written(cx));
        let destinations = self.written_destinations(cx);
        if destinations == self.destinations {
            let ask = Ask::of(move || Request::SetCredentialPolicy {
                name: name.clone(),
                policy: policy.clone(),
            });
            save(self, &vault, DOING, ask, window, cx, |_, _, _, _| {});
            return;
        }
        let asked = destinations.clone();
        let ask = Ask::of(move || Request::SetCredentialDestinations {
            name: name.clone(),
            destinations: asked.clone(),
        });
        if policy == self.policy {
            save(self, &vault, DOING, ask, window, cx, |_, _, _, _| {});
            return;
        }
        self.saving.busy = true;
        self.saving.failure = None;
        super::change(
            &vault,
            DOING,
            ask,
            window,
            cx,
            |form, answer, window, cx| {
                form.saving.busy = false;
                match answer {
                    Some(Ok(_)) => {
                        form.destinations = destinations;
                        form.submit(window, cx);
                    }
                    Some(Err(failure)) => form.saving.failure = Some(failure.report),
                    None => {}
                }
            },
        );
        cx.notify();
    }
}

const DOING: &str = "Changing a credential’s rules";

impl Render for RulesForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let kinds = PolicyKind::ALL.map(|kind| (kind, kind.label().into()));
        let kind = ui::choice(
            "Agents may use it",
            &self.kind,
            kinds.into(),
            move |kind, _, cx| {
                this.update(cx, |form, cx| {
                    form.kind = kind;
                    cx.notify();
                })
                .ok();
            },
        );
        let long = self
            .is_fixed()
            .then_some("Its list is too long to change here. `agent206 vault policy` can.");
        let kind = div().flex().child(kind);
        let mut fields = forms::fields().child(forms::field("Agents may use it", long, kind, cx));
        if let Some((label, field)) = self.listed() {
            let hint = "Their exact names, one a line. None: agents cannot use it.";
            fields = fields.child(forms::text_field(label, Some(hint), field, cx));
        }
        fields
            .child(forms::text_field(
                "May be sent to",
                Some("Addresses such as https://api.example.com, one a line. None: it is sent nowhere."),
                &self.to,
                cx,
            ))
            .child(forms::footer(self, "Save", cx))
    }
}
