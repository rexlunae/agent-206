//! The vault panel's controller: the broker session, what it last
//! reported and the flow in progress, with every request the panel makes.
use super::{
    Enrollment, Failure, Flow, TOTP_ACCOUNT, Task, agent_lists, credential_policy, credentials,
    offer,
};
use crate::error::record;
use crate::vault_backend::{Session, unexpected};
use crate::welcome::{VaultFacts, VaultProgress, VaultSeen};
use a206_vault_channel::{
    Code as BrokerError, Failure as VaultError, Reply, Request, Secret as WireSecret,
    Status as BrokerStatus,
};
use fc_dioxus::prelude::*;
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;

#[derive(Clone, Copy)]
pub(super) struct Panel {
    pub(super) allow_totp_removal: bool,
    pub(super) session: Signal<Session>,
    pub(super) status: Signal<Option<BrokerStatus>>,
    pub(super) failure: Signal<Option<Failure>>,
    /// A secondary failure that did not undo the main action (pairing after unlock).
    pub(super) warning: Signal<Option<Failure>>,
    /// The latest background re-read's failure, until a read succeeds.
    pub(super) poll_failure: Signal<Option<Failure>>,
    pub(super) notice: Signal<Option<&'static str>>,
    pub(super) busy: Signal<bool>,
    /// True while a user-initiated broker mutation/unlock/import request is in
    /// flight (distinct from background status checks and polling).
    pub(super) interactive_busy: Signal<bool>,
    pub(super) flow: Signal<Flow>,
    pub(super) held: Signal<Option<WireSecret>>,
    pub(super) enrollment: Signal<Option<Enrollment>>,
    pub(super) import_review: Signal<Option<a206_vault_channel::ImportReview>>,
    pub(super) import_totp: Signal<bool>,
    pub(super) import_result: Signal<Option<a206_vault_channel::ImportApplied>>,
    pub(super) credential_page: Signal<Option<a206_vault_channel::CredentialPage>>,
    pub(super) credential_failure: Signal<Option<Failure>>,
    pub(super) credential_read_failure: Signal<Option<Failure>>,
    pub(super) key_editor: Signal<bool>,
    pub(super) destination_editor: Signal<Option<credentials::DestinationDraft>>,
    pub(super) policy_editor: Signal<Option<credential_policy::PolicyDraft>>,
    /// A credential's agent access list being changed (AUTH-096).
    pub(super) agent_list: Signal<Option<agent_lists::ListDraft>>,
    pub(super) delete_credential: Signal<Option<String>>,
    /// The Get started checklist, when this panel is on that page.
    pub(super) progress: Option<VaultProgress>,
}
impl PartialEq for Panel {
    fn eq(&self, other: &Self) -> bool {
        // Each panel owns one stable set of signals. Children subscribe to
        // their values; identity distinguishes panels and gateway remounts.
        self.session == other.session
    }
}
/// A stopped broker holds no unlocked vault, so its vault reads as locked.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn stopped(root: &Path) -> BrokerStatus {
    BrokerStatus {
        exists: a206_broker::vault_path(root).exists(),
        unlocked: false,
        totp_enrolled: None,
        agent_access: None,
        step_up_active: false,
        gateway_paired: None,
    }
}
pub(super) fn broker_refused(error: &VaultError, expected: BrokerError) -> bool {
    error.code == expected
}
pub(super) fn failure(operation: &'static str, title: &str, error: &VaultError) -> Failure {
    let report = error.report.clone();
    record(operation, &report);
    Failure {
        title: title.to_owned(),
        report,
    }
}
/// Show a status failure without hiding the action failure that preceded it.
pub(super) fn keep_both(
    primary: &mut Option<Failure>,
    secondary: &mut Option<Failure>,
    status: Failure,
) {
    if primary.is_none() {
        *primary = Some(status);
    } else if secondary.is_none() {
        *secondary = Some(status);
    }
    // Both slots taken: the status failure is already recorded by `failure`.
}
impl Panel {
    pub(super) fn session(&self) -> Session {
        self.session.peek().clone()
    }
    /// Start an interactive user action unless another request is running;
    /// clears previous outcomes and holds `interactive_busy` until `finish()`.
    pub(super) fn begin(mut self) -> bool {
        if !self.begin_background() {
            return false;
        }
        self.interactive_busy.set(true);
        true
    }
    /// Start a background read-only status check without locking parent dialogs.
    fn begin_background(mut self) -> bool {
        if *self.busy.peek() {
            return false;
        }
        self.busy.set(true);
        self.failure.set(None);
        self.warning.set(None);
        self.notice.set(None);
        self.import_result.set(None);
        true
    }
    pub(super) fn fail(mut self, operation: &'static str, title: &str, error: &VaultError) {
        self.failure.set(Some(failure(operation, title, error)));
    }
    pub(super) async fn finish(mut self) {
        self.refresh().await;
        self.interactive_busy.set(false);
        self.busy.set(false);
    }
    pub(super) fn report(self, seen: VaultSeen) {
        if let Some(progress) = self.progress {
            progress.report(seen);
        }
    }
    pub(super) fn show(mut self, status: BrokerStatus) {
        if !status.unlocked {
            self.forget_credentials();
        }
        // Once a vault exists, vault-import migration is no longer shown or
        // valid, so discard any stale preview rather than holding a hidden lock.
        if status.exists && self.import_review.peek().is_some() {
            self.import_review.set(None);
            self.import_totp.set(false);
        }
        self.report(VaultSeen::Facts(VaultFacts {
            exists: status.exists,
            unlocked: status.unlocked,
            totp_enrolled: status.totp_enrolled,
            paired: status.gateway_paired,
        }));
        self.poll_failure.set(None);
        self.status.set(Some(status));
    }
    pub(super) fn forget_credentials(mut self) {
        // Forget the pending operation as well as its confirmation when the
        // vault locks or its state can no longer be confirmed.
        let deleting = matches!(
            &*self.flow.peek(),
            Flow::StepUp(Task::DeleteCredential { .. })
        );
        if deleting {
            self.flow.set(Flow::Idle);
        }
        self.credential_page.set(None);
        // A page error belongs to the previous lock/connection state. Keep
        // mutation failures separately so an uncertain save is never hidden.
        self.credential_read_failure.set(None);
        self.key_editor.set(false);
        self.destination_editor.set(None);
        self.policy_editor.set(None);
        self.agent_list.set(None);
        self.delete_credential.set(None);
    }
    /// The Get started page's background re-read. It never starts a broker,
    /// so a deliberate `vault stop` stays stopped, and its failure is shown
    /// apart from action failures and cleared by the next good read.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) async fn poll(mut self, root: &Path) {
        match self.session().status_if_running().await {
            Ok(found) => self.show(found.unwrap_or_else(|| stopped(root))),
            Err(error) => {
                // Offer no action on a state that could not be confirmed.
                self.report(VaultSeen::Unreadable);
                self.status.set(None);
                self.forget_credentials();
                self.poll_failure.set(Some(failure(
                    "vault_status",
                    "Could not re-read the vault state",
                    &error,
                )));
            }
        }
    }
    pub(super) async fn refresh(mut self) {
        match self.session().status().await {
            Ok(status) => self.show(status),
            Err(error) => {
                self.report(VaultSeen::Unreadable);
                self.status.set(None);
                self.forget_credentials();
                let status = failure("vault_status", "Could not read the vault state", &error);
                let (mut primary, mut secondary) = (self.failure.write(), self.warning.write());
                keep_both(&mut primary, &mut secondary, status);
            }
        }
    }
    pub(super) fn check(self) {
        if self.begin_background() {
            spawn(self.finish());
        }
    }
    pub(super) fn unlock(mut self, password: WireSecret, totp: Option<String>, create: bool) {
        if !self.begin() {
            return;
        }
        spawn(async move {
            let request = Request::Unlock {
                password: WireSecret::new(password.expose().to_owned()),
                totp: totp.map(WireSecret::new),
                create,
            };
            match self.session().call(request).await {
                Ok(_) => {
                    self.held.set(None);
                    self.flow.set(Flow::Idle);
                    self.after_unlock(false).await;
                }
                Err(error) if !create && broker_refused(&error, BrokerError::TotpRequired) => {
                    self.held.set(Some(password));
                    self.flow.set(Flow::UnlockCode);
                }
                Err(error) => {
                    self.held.set(None);
                    self.flow.set(Flow::Idle);
                    let title = if create {
                        "Could not create the vault"
                    } else {
                        "Could not unlock the vault"
                    };
                    self.fail("vault_unlock", title, &error);
                }
            }
            self.finish().await;
        });
    }
    pub(super) async fn after_unlock(mut self, imported: bool) {
        self.import_review.set(None);
        self.import_totp.set(false);
        // Both unlock and import grant a fresh step-up on this connection.
        match self.session().pair_if_running().await {
            Ok(true) => self.notice.set(Some(if imported {
                "Vault imported and gateway paired."
            } else {
                "Vault unlocked and gateway paired."
            })),
            Ok(false) => self.notice.set(Some(if imported {
                "Vault imported and unlocked. Start the gateway, then pair it here."
            } else {
                "Vault unlocked. Start the gateway, then pair it here so it can use credentials."
            })),
            Err(error) => {
                self.notice.set(Some(if imported {
                    "Vault imported and unlocked."
                } else {
                    "Vault unlocked."
                }));
                self.warning.set(Some(failure(
                    "vault_pair",
                    "The vault is unlocked, but the gateway could not be paired",
                    &error,
                )));
            }
        }
    }
    pub(super) fn lock(mut self) {
        if !self.begin() {
            return;
        }
        spawn(async move {
            match self.session().call(Request::Lock).await {
                Ok(_) => {
                    self.flow.set(Flow::Idle);
                    self.enrollment.set(None);
                    self.notice.set(Some("Vault locked."));
                }
                Err(error) => self.fail("vault_lock", "Could not lock the vault", &error),
            }
            self.finish().await;
        });
    }
    /// Run `task`, first asking for fresh authentication unless this
    /// connection already holds a step-up.
    pub(super) fn start(mut self, task: Task) {
        let active = self
            .status
            .peek()
            .as_ref()
            .is_some_and(|status| status.step_up_active);
        if !active {
            self.failure.set(None);
            self.notice.set(None);
            self.flow.set(Flow::StepUp(task));
            return;
        }
        if self.begin() {
            spawn(async move {
                self.perform(task).await;
                self.finish().await;
            });
        }
    }
    pub(super) fn step_up(self, task: Task, password: Option<WireSecret>, totp: Option<String>) {
        if !self.begin() {
            return;
        }
        spawn(async move {
            match self
                .session()
                .call(Request::StepUp {
                    password,
                    totp: totp.map(WireSecret::new),
                })
                .await
            {
                Ok(_) => self.perform(task).await,
                // Each code works once; the one just used to unlock is refused.
                Err(error) if broker_refused(&error, BrokerError::TotpReplayed) => self.fail(
                    "vault_step_up",
                    "That code was already used; enter the next one from your app",
                    &error,
                ),
                Err(error) => self.fail("vault_step_up", "Could not confirm it is you", &error),
            }
            self.finish().await;
        });
    }
    pub(super) async fn perform(mut self, task: Task) {
        match task.clone() {
            Task::DeleteCredential { name } => {
                match self
                    .session()
                    .call(Request::DeleteCredential { name })
                    .await
                {
                    Ok(Reply::Ok) => {
                        self.flow.set(Flow::Idle);
                        self.delete_credential.set(None);
                        self.notice.set(Some("Credential deleted."));
                        self.credential_page.set(None);
                        self.credential_read_failure.set(None);
                    }
                    Err(error) if broker_refused(&error, BrokerError::StepUpRequired) => {
                        self.flow.set(Flow::StepUp(task));
                    }
                    result => {
                        self.flow.set(Flow::Idle);
                        // An uncertain write must not leave a one-click retry
                        // against stale metadata. Reload, then confirm again.
                        self.delete_credential.set(None);
                        self.credential_page.set(None);
                        self.credential_read_failure.set(None);
                        self.fail("vault_delete_credential", "Deletion not confirmed; check refreshed credentials before trying again", &result.err().unwrap_or_else(unexpected));
                    }
                }
            }
            Task::SetCredentialPolicy { name, policy } => {
                match self
                    .session()
                    .call(Request::SetCredentialPolicy { name, policy })
                    .await
                {
                    Ok(Reply::Ok) => {
                        self.flow.set(Flow::Idle);
                        self.policy_editor.set(None);
                        self.notice.set(Some("Credential policy saved. Its enabled state and destinations are unchanged."));
                        self.credential_page.set(None);
                        self.credential_read_failure.set(None);
                    }
                    Err(error) if broker_refused(&error, BrokerError::StepUpRequired) => {
                        self.flow.set(Flow::StepUp(task))
                    }
                    result => {
                        self.flow.set(Flow::Idle);
                        let error = result.err().unwrap_or_else(unexpected);
                        self.fail("vault_credential_policy", if error.report.kind == a206_core::ErrorKind::InvalidRequest {
                            "Policy rejected; correct the scope identifiers and retry"
                        } else { "Policy change not confirmed; cancel the edit and refresh credentials before retrying" }, &error);
                    }
                }
            }
            Task::SetAgentList {
                name,
                incarnation,
                expected,
                agents,
            } => {
                match self
                    .session()
                    .call(Request::SetAgentList {
                        name,
                        incarnation,
                        expected,
                        agents,
                    })
                    .await
                {
                    Ok(Reply::Ok) => {
                        self.flow.set(Flow::Idle);
                        self.agent_list.set(None);
                        self.notice.set(Some("Access list saved. The credential's policy, destinations and enabled state are unchanged."));
                    }
                    Err(error) if broker_refused(&error, BrokerError::StepUpRequired) => {
                        self.flow.set(Flow::StepUp(task));
                    }
                    result => {
                        self.flow.set(Flow::Idle);
                        let error = result.err().unwrap_or_else(unexpected);
                        let title = match error.report.kind {
                            // Changed since it was read: read it again before deciding.
                            a206_core::ErrorKind::Conflict => {
                                self.agent_list.set(None);
                                "The access list changed since you opened it; open it again to see it"
                            }
                            a206_core::ErrorKind::InvalidRequest => {
                                "Access list rejected; correct it and retry"
                            }
                            _ => {
                                self.agent_list.set(None);
                                "Access list change not confirmed; open it again before retrying"
                            }
                        };
                        self.fail("vault_agent_list", title, &error);
                    }
                }
            }
            Task::SetCredentialDestinations { name, destinations } => {
                match self
                    .session()
                    .call(Request::SetCredentialDestinations { name, destinations })
                    .await
                {
                    Ok(Reply::Ok) => {
                        self.flow.set(Flow::Idle);
                        self.destination_editor.set(None);
                        self.notice.set(Some("Credential destinations saved. Its policy and enabled state are unchanged."));
                        self.credential_page.set(None);
                        self.credential_read_failure.set(None);
                    }
                    Err(error) if broker_refused(&error, BrokerError::StepUpRequired) => {
                        self.flow.set(Flow::StepUp(task));
                    }
                    result => {
                        self.flow.set(Flow::Idle);
                        let error = result.err().unwrap_or_else(unexpected);
                        self.fail(
                            "vault_credential_destinations",
                            credentials::destination_failure_title(&error),
                            &error,
                        );
                    }
                }
            }
            Task::SetCredentialDisabled { name, disabled } => {
                match self
                    .session()
                    .call(Request::SetCredentialDisabled { name, disabled })
                    .await
                {
                    Ok(Reply::Ok) => {
                        self.flow.set(Flow::Idle);
                        self.notice.set(Some(if disabled { "Credential disabled." } else { "Credential enabled. Its policy and destination restrictions still apply." }));
                        // Reload metadata from the broker; never optimistically change a row.
                        self.credential_page.set(None);
                        self.credential_read_failure.set(None);
                    }
                    Err(error) if broker_refused(&error, BrokerError::StepUpRequired) => {
                        self.flow.set(Flow::StepUp(task));
                    }
                    result => {
                        self.flow.set(Flow::Idle);
                        self.fail(
                            "vault_credential_state",
                            "Credential change not confirmed; refresh credentials before retrying",
                            &result.err().unwrap_or_else(unexpected),
                        );
                    }
                }
            }
            Task::SetAgentAccess(enabled) => {
                match self
                    .session()
                    .call(Request::SetAgentAccess { enabled })
                    .await
                {
                    Ok(Reply::Ok) => {
                        self.flow.set(Flow::Idle);
                        self.notice.set(Some(if enabled {
                            "Agent credential access enabled. Individual credential policies still apply."
                        } else {
                            "Agent credential access disabled."
                        }));
                    }
                    Err(error) if broker_refused(&error, BrokerError::StepUpRequired) => {
                        self.flow.set(Flow::StepUp(task));
                    }
                    result => {
                        self.flow.set(Flow::Idle);
                        self.fail(
                            "vault_agent_access",
                            "Could not change agent credential access",
                            &result.err().unwrap_or_else(unexpected),
                        );
                    }
                }
            }
            Task::AddCredential => {
                self.flow.set(Flow::Idle);
                self.key_editor.set(true);
            }
            Task::Pair => match self.session().pair_gateway().await {
                Ok(()) => {
                    self.flow.set(Flow::Idle);
                    self.notice.set(Some("Gateway paired with the vault."));
                }
                // The step-up this panel saw has expired: ask for it again.
                Err(error) if broker_refused(&error, BrokerError::StepUpRequired) => {
                    self.flow.set(Flow::StepUp(task));
                }
                Err(error) => {
                    self.flow.set(Flow::Idle);
                    self.fail("vault_pair", "The gateway could not be paired", &error);
                }
            },
            Task::Enroll => {
                let account = TOTP_ACCOUNT.to_owned();
                match self.session().call(Request::BeginTotp { account }).await {
                    Ok(Reply::TotpEnrollment {
                        otpauth_url,
                        manual_key,
                        ..
                    }) => {
                        self.enrollment.set(Some(Enrollment {
                            graphic: crate::totp_enrollment::Graphic::encode(otpauth_url.expose()),
                            otpauth_url,
                            manual_key,
                        }));
                        self.flow.set(Flow::Confirm);
                    }
                    Ok(_) => {
                        self.flow.set(Flow::Idle);
                        self.fail(
                            "vault_totp_begin",
                            "Could not start enrollment",
                            &unexpected(),
                        );
                    }
                    Err(error) if broker_refused(&error, BrokerError::StepUpRequired) => {
                        self.flow.set(Flow::StepUp(task));
                    }
                    Err(error) => {
                        self.flow.set(Flow::Idle);
                        self.fail("vault_totp_begin", "Could not start enrollment", &error);
                    }
                }
            }
        }
    }
    pub(super) fn confirm(mut self, code: String) {
        if !self.begin() {
            return;
        }
        spawn(async move {
            match self
                .session()
                .call(Request::ConfirmTotp {
                    code: WireSecret::new(code),
                })
                .await
            {
                Ok(_) => {
                    self.enrollment.set(None);
                    self.flow.set(Flow::Idle);
                    self.notice.set(Some("Two-factor authentication enrolled."));
                }
                // A mistyped or expired code can be retried with the next one.
                Err(error)
                    if broker_refused(&error, BrokerError::AuthenticationFailed)
                        || error.code == BrokerError::ClockDrift =>
                {
                    self.fail(
                        "vault_totp_confirm",
                        "That code did not match; try the next one",
                        &error,
                    )
                }
                Err(error) => {
                    self.enrollment.set(None);
                    self.flow.set(Flow::Idle);
                    self.fail("vault_totp_confirm", "Enrollment did not finish", &error);
                }
            }
            self.finish().await;
        });
    }
    pub(super) fn take_held(mut self) -> Option<WireSecret> {
        self.held.write().take()
    }
    pub(super) fn remove_totp(mut self, password: WireSecret, code: WireSecret) {
        if !self.begin() {
            return;
        }
        spawn(async move {
            match self
                .session()
                .call(Request::RemoveTotp { password, code })
                .await
            {
                Ok(Reply::Ok) => {
                    self.flow.set(Flow::Idle);
                    self.notice.set(Some("Two-factor authentication removed. Your vault still requires its password."));
                }
                Ok(_) => self.fail(
                    "vault_totp_remove",
                    "Removal was not confirmed; check the vault state before retrying",
                    &unexpected(),
                ),
                Err(error) => self.fail(
                    "vault_totp_remove",
                    "Could not remove two-factor authentication",
                    &error,
                ),
            }
            self.finish().await;
        });
    }
    pub(super) fn request_totp_removal(mut self) {
        if !*self.busy.peek()
            && *self.flow.peek() == Flow::Idle
            && self
                .status
                .peek()
                .as_ref()
                .is_some_and(|s| offer(s, self.allow_totp_removal).remove_totp)
        {
            self.failure.set(None);
            self.notice.set(None);
            self.flow.set(Flow::RemoveTotp);
        }
    }
    pub(super) fn cancel(mut self) {
        let pending = self.enrollment.peek().is_some();
        self.held.set(None);
        self.enrollment.set(None);
        self.flow.set(Flow::Idle);
        // Also discard the broker-held pending seed, rather than only hiding it.
        if pending && self.begin() {
            spawn(async move {
                if let Err(error) = self.session().call(Request::CancelTotp).await {
                    self.fail("vault_totp_cancel", "Could not cancel enrollment", &error);
                }
                self.finish().await;
            });
        }
    }
}
