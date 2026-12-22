//! Attenuating WASM extension lifecycle hooks (`PreToolUse`, `PostToolUse`,
//! `RunStop`; INT-027, AUTH-042).
//!
//! Security invariants:
//! - Hooks MUST strictly attenuate AUTH-030 decisions. `HookVerdict` cannot
//!   represent `Allow` or grant widening, and [`attenuate_permission`] takes
//!   `Ord::min` over `Deny < Ask < Allow`.
//! - A `PreToolUse` hook execution error (trap, timeout, fuel exhaustion,
//!   ABI violation, invalid verdict or worker failure) fails closed to
//!   [`ToolPermission::Deny`] with a structured [`ErrorReport`] and trace note.
//! - Only enabled extensions whose declared hook capabilities are granted and
//!   within the conversation's effective scope run.
//! - Payloads are bounded and redacted before leaving the gateway; they never
//!   contain raw secret values or approval IDs.
//! - Hooks never block cancellation: `PreToolUse` and `PostToolUse` race
//!   against the run's cancellation token, and `RunStop` on a cancelled run
//!   never delays cancellation return.
use super::{Gateway, Result, run};
use crate::{
    extension_host::{ExtensionError, ExtensionHook, ExtensionHost, HOOK_TIMEOUT, Scope},
    tools::ToolScope,
};
use a206_core::{
    ErrorKind, ErrorReport, HookNote, Id, ToolCall, ToolCallState, ToolPermission,
    extension::{HookEvent, HookPayload, HookVerdict, MAX_HOOK_SUMMARY, MAX_HOOK_TEXT},
};
use futures_util::future::BoxFuture;
use std::{sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

/// Maximum advisory hook trace notes retained on a single [`ToolCall`].
pub const MAX_HOOK_NOTES: usize = 16;
/// Overall wall-clock budget for all `RunStop` hooks of one run.
pub const RUN_STOP_BUDGET: Duration = Duration::from_secs(5);

/// Strictly narrow a gateway [`ToolPermission`] by a single hook verdict
/// (AUTH-042).
///
/// Because [`ToolPermission`] is ordered `Deny < Ask < Allow`, taking
/// [`Ord::min`] guarantees the effective permission is always `<= base`.
pub fn attenuate_permission(base: ToolPermission, verdict: &HookVerdict) -> ToolPermission {
    let cap = match verdict {
        HookVerdict::Continue | HookVerdict::Annotate { .. } => ToolPermission::Allow,
        HookVerdict::Ask { .. } => ToolPermission::Ask,
        HookVerdict::Deny { .. } => ToolPermission::Deny,
    };
    base.min(cap)
}

/// Which hook explicitly denied a tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HookDenial {
    pub extension: String,
    pub hook: String,
    pub reason: String,
}

/// Which hook failed during `PreToolUse`, forcing fail-closed denial.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HookFailure {
    pub extension: String,
    pub hook: String,
    pub report: ErrorReport,
}

/// Combined result of evaluating `PreToolUse` hooks over an AUTH-030 decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PreToolDecision {
    pub permission: ToolPermission,
    /// `true` when any `PreToolUse` hook returned `HookVerdict::Ask` (whether
    /// the gateway's base permission was `Allow` or already `Ask`), so a
    /// subsequent base policy lift to `Allow` must not auto-release the
    /// approval wait (AUTH-042).
    pub hook_asked: bool,
    pub denied_by: Option<HookDenial>,
    pub failed_by: Option<HookFailure>,
    pub notes: Vec<HookNote>,
}

impl PreToolDecision {
    pub(super) fn new(base: ToolPermission) -> Self {
        Self {
            permission: base,
            hook_asked: false,
            denied_by: None,
            failed_by: None,
            notes: Vec::new(),
        }
    }

    /// Apply one validated `PreToolUse` verdict, strictly attenuating `self`.
    pub(super) fn apply_verdict(&mut self, extension: &str, hook: &str, verdict: HookVerdict) {
        if let Err(err) = verdict.validate() {
            let report = ErrorReport::new(ErrorKind::Protocol, err.to_string());
            self.apply_failure(extension, hook, report);
            return;
        }
        let before = self.permission;
        self.permission = attenuate_permission(before, &verdict);
        match verdict {
            HookVerdict::Continue => {}
            HookVerdict::Annotate { message } => {
                self.push_note(extension, hook, HookEvent::PreToolUse, &message);
            }
            HookVerdict::Ask { reason } => {
                if self.permission == ToolPermission::Ask {
                    self.hook_asked = true;
                }
                let clean = sanitize_note(&reason);
                self.push_note(
                    extension,
                    hook,
                    HookEvent::PreToolUse,
                    &format!("escalated to Ask: {clean}"),
                );
            }
            HookVerdict::Deny { reason } => {
                let clean = sanitize_note(&reason);
                if self.denied_by.is_none() && self.failed_by.is_none() {
                    self.denied_by = Some(HookDenial {
                        extension: extension.to_owned(),
                        hook: hook.to_owned(),
                        reason: clean.clone(),
                    });
                }
                self.push_note(
                    extension,
                    hook,
                    HookEvent::PreToolUse,
                    &format!("denied call: {clean}"),
                );
            }
        }
    }

    /// Fail closed on any `PreToolUse` hook execution error (AUTH-042): the
    /// decision becomes [`ToolPermission::Deny`], never relaxing `Ask`/`Deny`
    /// and never letting an unverified `Allow` pass. Every link in `report` is
    /// redacted and stripped of hidden characters before it is retained.
    pub(super) fn apply_failure(&mut self, extension: &str, hook: &str, report: ErrorReport) {
        self.permission = ToolPermission::Deny;
        let report = sanitize_report(report);
        let summary = sanitize_note(&report.message);
        if self.failed_by.is_none() && self.denied_by.is_none() {
            self.failed_by = Some(HookFailure {
                extension: extension.to_owned(),
                hook: hook.to_owned(),
                report,
            });
        }
        self.push_note(
            extension,
            hook,
            HookEvent::PreToolUse,
            &format!("hook failed closed: {summary}"),
        );
    }

    fn push_note(&mut self, extension: &str, hook: &str, event: HookEvent, raw: &str) {
        if self.notes.len() >= MAX_HOOK_NOTES {
            return;
        }
        self.notes.push(HookNote {
            extension: extension.to_owned(),
            hook: hook.to_owned(),
            event,
            message: sanitize_note(raw),
        });
    }
}

/// Remove invisible/bidi control characters and Unicode tag runs, and redact
/// any secret-shaped text.
fn strip_hidden_and_redact(text: &str) -> String {
    let (without_tags, _) = a206_injection_scan::remove_hidden(text.to_owned());
    let without_hidden: String = without_tags
        .chars()
        .filter(|c| {
            !matches!(
                c,
                '\u{00AD}'
                    | '\u{180E}'
                    | '\u{200B}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2060}'..='\u{2064}'
                    | '\u{2066}'..='\u{2069}'
                    | '\u{FEFF}'
            )
        })
        .collect();
    match a206_leak_scan::redact(&without_hidden) {
        Some(redacted) => redacted.text,
        None => without_hidden,
    }
}

/// Strip hidden characters and redact secret-shaped text from every link of an
/// [`ErrorReport`] cause chain while preserving its structured kinds and links.
pub(super) fn sanitize_report(mut report: ErrorReport) -> ErrorReport {
    let mut link = Some(&mut report);
    while let Some(entry) = link {
        entry.message = strip_hidden_and_redact(&entry.message);
        link = entry.source.as_deref_mut();
    }
    report
}

/// Capture a hook failure as a redacted [`ErrorReport`] and record the redacted
/// report via tracing so raw guest error text never reaches logs or history.
fn capture_hook_error(
    operation: &'static str,
    error: &(dyn std::error::Error + 'static),
) -> ErrorReport {
    let report = sanitize_report(crate::error::report(error));
    crate::error::record(operation, &report);
    report
}

/// Remove invisible/bidi control characters and Unicode tag runs, redact any
/// secret-shaped text, and truncate at a UTF-8 character boundary within
/// `limit` bytes.
fn sanitize_text(text: &str, limit: usize) -> String {
    truncate_utf8(strip_hidden_and_redact(text), limit)
}

pub(super) fn sanitize_summary(text: &str) -> String {
    sanitize_text(text, MAX_HOOK_SUMMARY)
}

fn sanitize_note(text: &str) -> String {
    sanitize_text(text, MAX_HOOK_TEXT)
}

fn truncate_utf8(mut text: String, limit: usize) -> String {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text
}

pub(super) fn pre_tool_payload(thread: Id, tool: &str, arguments: &str) -> HookPayload {
    HookPayload {
        thread: thread.to_string(),
        tool: Some(tool.to_owned()),
        arguments_summary: Some(sanitize_summary(arguments)),
        outcome: None,
        output_summary: None,
        redacted: false,
        injection_detected: false,
    }
}

pub(super) fn post_tool_payload(thread: Id, call: &ToolCall) -> HookPayload {
    let outcome = match call.state {
        ToolCallState::Succeeded => "succeeded",
        ToolCallState::Failed => "failed",
        ToolCallState::Denied => "denied",
        ToolCallState::Cancelled => "cancelled",
        ToolCallState::Skipped => "skipped",
        ToolCallState::Requested | ToolCallState::AwaitingApproval | ToolCallState::Running => {
            "incomplete"
        }
    };
    HookPayload {
        thread: thread.to_string(),
        tool: Some(call.tool.clone()),
        arguments_summary: Some(sanitize_summary(&call.arguments)),
        outcome: Some(outcome.to_owned()),
        // `call.output` is already redacted and injection-scanned; sanitize
        // again defensively and bound to MAX_HOOK_SUMMARY.
        output_summary: call.output.as_deref().map(sanitize_summary),
        redacted: !call.redactions.is_empty(),
        injection_detected: !call.injection.is_empty(),
    }
}

pub(super) fn run_stop_payload(thread: Id, outcome: &str, summary: Option<&str>) -> HookPayload {
    HookPayload {
        thread: thread.to_string(),
        tool: None,
        arguments_summary: None,
        outcome: Some(outcome.to_owned()),
        output_summary: summary.map(sanitize_summary),
        redacted: false,
        injection_detected: false,
    }
}

/// Dispatches lifecycle hooks to the extension runtime. Production uses
/// [`ExtensionHookRunner`] backed by [`ExtensionHost`]; tests may supply an
/// in-process WASM runner without spawning the CLI worker binary.
pub(crate) trait HookRunner: Send + Sync + 'static {
    fn list_hooks(
        &self,
        event: HookEvent,
        tool: Option<&str>,
        scope: &Scope,
    ) -> std::result::Result<Vec<ExtensionHook>, ExtensionError>;

    fn run_hook<'a>(
        &'a self,
        hook: &'a ExtensionHook,
        payload: HookPayload,
        scope: Scope,
        deadline: tokio::time::Instant,
    ) -> BoxFuture<'a, std::result::Result<HookVerdict, ExtensionError>>;
}

pub(crate) struct ExtensionHookRunner(pub(crate) ExtensionHost);

impl HookRunner for ExtensionHookRunner {
    fn list_hooks(
        &self,
        event: HookEvent,
        tool: Option<&str>,
        scope: &Scope,
    ) -> std::result::Result<Vec<ExtensionHook>, ExtensionError> {
        self.0.hooks_for(event, tool, scope)
    }

    fn run_hook<'a>(
        &'a self,
        hook: &'a ExtensionHook,
        payload: HookPayload,
        scope: Scope,
        deadline: tokio::time::Instant,
    ) -> BoxFuture<'a, std::result::Result<HookVerdict, ExtensionError>> {
        Box::pin(async move {
            self.0
                .call_hook_until(
                    &hook.extension,
                    &hook.spec.name,
                    hook.spec.event,
                    payload,
                    scope,
                    Some(deadline),
                )
                .await
        })
    }
}

impl Gateway {
    /// Build an extension execution [`Scope`] for a lifecycle hook, carrying a
    /// live [`CurrentCeiling`](crate::extension_host::CurrentCeiling) so
    /// staffing or capability revocations take effect immediately on every
    /// relayed host call (AUTH-042).
    pub(super) fn hook_scope(&self, scope: &ToolScope) -> Scope {
        let store = Arc::clone(&self.store);
        let thread = scope.thread;
        Scope {
            workspace: scope.workspace.clone(),
            ceiling: Some(scope.capabilities.clone()),
            current: Some(crate::extension_host::CurrentCeiling::new(move || {
                let store = store.lock().ok()?;
                crate::gateway::current_capabilities(&store, thread)
            })),
            project_skills: None,
            folders: Some(scope.thread),
            use_for: scope.use_for(),
        }
    }

    /// Override the lifecycle hook runner in unit tests (e.g. to execute real
    /// WASM hook modules in-process without needing the CLI worker binary).
    #[cfg(test)]
    pub(crate) fn with_hook_runner(mut self, runner: Arc<dyn HookRunner>) -> Self {
        self.hooks = runner;
        self
    }

    /// Evaluate enabled `PreToolUse` hooks strictly after the gateway's
    /// AUTH-030 decision (INT-027, AUTH-042).
    ///
    /// Returns `Ok(None)` if `run.cancel` was cancelled while a hook ran.
    pub(super) async fn run_pre_tool_hooks(
        &self,
        run: &run::Native,
        scope: &ToolScope,
        base: ToolPermission,
        tool: &str,
        arguments: &str,
    ) -> Result<Option<PreToolDecision>> {
        let mut decision = PreToolDecision::new(base);
        // AUTH-042: an AUTH-030 Deny cannot be widened by any hook.
        if base == ToolPermission::Deny {
            return Ok(Some(decision));
        }
        let ext_scope = self.hook_scope(scope);
        let hooks = match self
            .hooks
            .list_hooks(HookEvent::PreToolUse, Some(tool), &ext_scope)
        {
            Ok(hooks) => hooks,
            Err(error) => {
                let report = capture_hook_error("hook_list", &error);
                decision.apply_failure("gateway", "pre_tool_use", report);
                return Ok(Some(decision));
            }
        };
        if hooks.is_empty() {
            return Ok(Some(decision));
        }
        let payload = pre_tool_payload(run.thread, tool, arguments);
        for hook in &hooks {
            if run.cancel.is_cancelled() {
                return Ok(None);
            }
            let call = tokio::time::timeout(
                HOOK_TIMEOUT,
                self.hooks.run_hook(
                    hook,
                    payload.clone(),
                    ext_scope.clone(),
                    tokio::time::Instant::now() + HOOK_TIMEOUT,
                ),
            );
            let outcome = tokio::select! {
                outcome = call => outcome,
                _ = run.cancel.cancelled() => return Ok(None),
            };
            match outcome {
                Ok(Ok(verdict)) => {
                    decision.apply_verdict(&hook.extension, &hook.spec.name, verdict);
                }
                Ok(Err(error)) => {
                    let report = capture_hook_error("pre_tool_hook", &error);
                    decision.apply_failure(&hook.extension, &hook.spec.name, report);
                }
                Err(elapsed) => {
                    let error = ExtensionError::Timeout(elapsed);
                    let report = capture_hook_error("pre_tool_hook", &error);
                    decision.apply_failure(&hook.extension, &hook.spec.name, report);
                }
            }
            if decision.permission == ToolPermission::Deny {
                break;
            }
        }
        Ok(Some(decision))
    }

    /// Evaluate enabled `PostToolUse` hooks after redaction and injection
    /// scanning (INT-027, AUTH-042), re-reading the conversation's live scope
    /// so grants withdrawn while the tool ran are never retained.
    ///
    /// Returns `Ok(None)` if `run.cancel` was cancelled while a hook ran.
    pub(super) async fn run_post_tool_hooks(
        &self,
        run: &run::Native,
        call: &ToolCall,
    ) -> Result<Option<Vec<HookNote>>> {
        if run.cancel.is_cancelled() {
            return Ok(None);
        }
        let scope = self.scope(run.thread)?;
        let ext_scope = self.hook_scope(&scope);
        let hooks =
            match self
                .hooks
                .list_hooks(HookEvent::PostToolUse, Some(&call.tool), &ext_scope)
            {
                Ok(hooks) => hooks,
                Err(error) => {
                    let report = sanitize_report(crate::error::report(&error));
                    tracing::warn!(
                        error = &report as &dyn std::error::Error,
                        thread = %run.thread,
                        tool = %call.tool,
                        "could not list PostToolUse hooks"
                    );
                    return Ok(Some(Vec::new()));
                }
            };
        if hooks.is_empty() {
            return Ok(Some(Vec::new()));
        }
        let payload = post_tool_payload(run.thread, call);
        let mut notes = Vec::new();
        for hook in &hooks {
            if run.cancel.is_cancelled() {
                return Ok(None);
            }
            let fut = tokio::time::timeout(
                HOOK_TIMEOUT,
                self.hooks.run_hook(
                    hook,
                    payload.clone(),
                    ext_scope.clone(),
                    tokio::time::Instant::now() + HOOK_TIMEOUT,
                ),
            );
            let outcome = tokio::select! {
                outcome = fut => outcome,
                _ = run.cancel.cancelled() => return Ok(None),
            };
            let note = match outcome {
                Ok(Ok(verdict)) => match verdict.validate() {
                    Ok(()) => match verdict {
                        HookVerdict::Continue => None,
                        HookVerdict::Annotate { message } => Some(sanitize_note(&message)),
                        HookVerdict::Ask { reason } => {
                            Some(format!("post-tool flag (ask): {}", sanitize_note(&reason)))
                        }
                        HookVerdict::Deny { reason } => {
                            Some(format!("post-tool flag (deny): {}", sanitize_note(&reason)))
                        }
                    },
                    Err(err) => {
                        let report = sanitize_report(crate::error::report(&err));
                        tracing::warn!(
                            error = &report as &dyn std::error::Error,
                            extension = %hook.extension,
                            hook = %hook.spec.name,
                            thread = %run.thread,
                            tool = %call.tool,
                            "PostToolUse hook returned an invalid verdict"
                        );
                        Some(format!(
                            "post-tool hook error: {}",
                            sanitize_note(&report.message)
                        ))
                    }
                },
                Ok(Err(error)) => {
                    let report = sanitize_report(crate::error::report(&error));
                    tracing::warn!(
                        error = &report as &dyn std::error::Error,
                        extension = %hook.extension,
                        hook = %hook.spec.name,
                        thread = %run.thread,
                        tool = %call.tool,
                        "PostToolUse hook failed"
                    );
                    Some(format!(
                        "post-tool hook error: {}",
                        sanitize_note(&report.message)
                    ))
                }
                Err(elapsed) => {
                    let error = ExtensionError::Timeout(elapsed);
                    let report = sanitize_report(crate::error::report(&error));
                    tracing::warn!(
                        error = &report as &dyn std::error::Error,
                        extension = %hook.extension,
                        hook = %hook.spec.name,
                        thread = %run.thread,
                        tool = %call.tool,
                        "PostToolUse hook timed out"
                    );
                    Some(format!(
                        "post-tool hook timed out: {}",
                        sanitize_note(&report.message)
                    ))
                }
            };
            if let Some(message) = note
                && call.hook_notes.len() + notes.len() < MAX_HOOK_NOTES
            {
                notes.push(HookNote {
                    extension: hook.extension.clone(),
                    hook: hook.spec.name.clone(),
                    event: HookEvent::PostToolUse,
                    message,
                });
            }
        }
        Ok(Some(notes))
    }

    /// Notify enabled `RunStop` hooks when a native run ends (INT-027, AUTH-042).
    ///
    /// Never blocks cancellation: on `cancelled == true`, any enabled `RunStop`
    /// hooks are dispatched on a single bounded background task capped by
    /// [`RUN_STOP_BUDGET`] and gateway shutdown (`self.stop`).
    pub(super) async fn run_stop_hooks(
        &self,
        thread: Id,
        outcome: &'static str,
        summary: Option<String>,
        cancel: &CancellationToken,
        cancelled: bool,
    ) {
        let Ok(scope) = self.scope(thread) else {
            return;
        };
        let ext_scope = self.hook_scope(&scope);
        let hooks = match self.hooks.list_hooks(HookEvent::RunStop, None, &ext_scope) {
            Ok(hooks) if !hooks.is_empty() => hooks,
            Ok(_) => return,
            Err(error) => {
                let report = sanitize_report(crate::error::report(&error));
                tracing::warn!(
                    error = &report as &dyn std::error::Error,
                    thread = %thread,
                    "could not list RunStop hooks"
                );
                return;
            }
        };
        let payload = run_stop_payload(thread, outcome, summary.as_deref());
        let runner = Arc::clone(&self.hooks);
        let stop = self.stop.clone();
        if cancelled {
            // Deliberately detached: a cancelled run must return immediately
            // without waiting on extension hooks, while still delivering a
            // time-bounded `RunStop` notification cancelled on gateway stop.
            tokio::spawn(async move {
                deliver_run_stop(runner, hooks, payload, ext_scope, thread, stop).await;
            });
        } else {
            let abort = cancel.child_token();
            tokio::select! {
                () = deliver_run_stop(runner, hooks, payload, ext_scope, thread, stop) => {}
                () = abort.cancelled() => {}
            }
        }
    }
}

async fn deliver_run_stop(
    runner: Arc<dyn HookRunner>,
    hooks: Vec<ExtensionHook>,
    payload: HookPayload,
    scope: Scope,
    thread: Id,
    stop: CancellationToken,
) {
    let deadline = tokio::time::Instant::now() + RUN_STOP_BUDGET;
    for hook in &hooks {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() || stop.is_cancelled() {
            break;
        }
        let per_hook = remaining.min(HOOK_TIMEOUT);
        let fut = tokio::time::timeout(
            per_hook,
            runner.run_hook(
                hook,
                payload.clone(),
                scope.clone(),
                tokio::time::Instant::now() + per_hook,
            ),
        );
        let result = tokio::select! {
            result = fut => result,
            () = stop.cancelled() => break,
        };
        match result {
            Ok(Ok(verdict)) => {
                if let Err(err) = verdict.validate() {
                    let report = sanitize_report(crate::error::report(&err));
                    tracing::warn!(
                        error = &report as &dyn std::error::Error,
                        extension = %hook.extension,
                        hook = %hook.spec.name,
                        thread = %thread,
                        "RunStop hook returned an invalid verdict"
                    );
                } else {
                    let kind = match verdict {
                        HookVerdict::Continue => "continue",
                        HookVerdict::Annotate { .. } => "annotate",
                        HookVerdict::Ask { .. } => "ask",
                        HookVerdict::Deny { .. } => "deny",
                    };
                    tracing::debug!(
                        extension = %hook.extension,
                        hook = %hook.spec.name,
                        thread = %thread,
                        verdict = kind,
                        "RunStop hook completed"
                    );
                }
            }
            Ok(Err(error)) => {
                let report = sanitize_report(crate::error::report(&error));
                tracing::warn!(
                    error = &report as &dyn std::error::Error,
                    extension = %hook.extension,
                    hook = %hook.spec.name,
                    thread = %thread,
                    "RunStop hook failed"
                );
            }
            Err(elapsed) => {
                let error = ExtensionError::Timeout(elapsed);
                let report = sanitize_report(crate::error::report(&error));
                tracing::warn!(
                    error = &report as &dyn std::error::Error,
                    extension = %hook.extension,
                    hook = %hook.spec.name,
                    thread = %thread,
                    "RunStop hook timed out"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests;
