//! Drives an ACP agent with the official client SDK, advertising no client
//! filesystem or terminal capabilities: the agent uses its own tools, which
//! its OS sandbox confines to the thread's grants.
use super::{BackendError, Progress, Result, check, isolation::Process, rpc};
use crate::provider::Encoded;
use a206_core::*;
use agent_client_protocol::{
    Client, Lines,
    schema::{ProtocolVersion, v1::*},
};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
/// What differs between the agents this client drives.
pub struct Session {
    /// The agent's name in progress, errors and notes to the model.
    pub label: String,
    /// `_meta` for `session/new`, such as the Claude adapter's options.
    pub meta: Option<serde_json::Map<String, serde_json::Value>>,
    /// The grants a permission request may be approved within; `None`
    /// refuses every request, for an agent given its tools up front.
    pub approve_within: Option<std::collections::BTreeSet<Capability>>,
    /// The conversation's mode and whether it is in a project, to say how a
    /// refused grant could be had.
    pub grant_context: Option<GrantContext>,
}

/// What decides whether a conversation can hold a grant it lacks.
#[derive(Clone, Copy)]
pub struct GrantContext {
    pub mode: Mode,
    pub project: bool,
}

/// How the user could give an ACP conversation `need`, which it lacks: only
/// what changing a setting can fix, and what it can't when nothing can.
fn grant_hint(need: Capability, context: GrantContext) -> String {
    if !CodingBackend::Acp.grantable().contains(&need) {
        return "an ACP agent's tool calls can't be granted it".into();
    }
    if need.toward_project() && !context.project {
        return "only a project conversation can have it".into();
    }
    if !context.mode.ceiling().contains(&need) {
        return format!(
            "{} mode doesn't allow it; switch the conversation to a mode that does, such as Code",
            context.mode.label()
        );
    }
    if need == Capability::Execute {
        // An untrusted folder drops commands from the run's copy of the
        // grant, so a refusal can't tell that from an unticked box.
        return "tick it in the conversation's details; if it is ticked, the project's folder isn't trusted".into();
    }
    "tick it in the conversation's details".into()
}

/// The grant an ACP tool call of `kind` needs; `None` for kinds never
/// approved (mode switches and unclassified tools).
fn needs(kind: ToolKind) -> Option<Capability> {
    match kind {
        ToolKind::Read | ToolKind::Search => Some(Capability::ReadWorkspace),
        ToolKind::Edit | ToolKind::Delete | ToolKind::Move => Some(Capability::WriteWorkspace),
        ToolKind::Execute => Some(Capability::Execute),
        ToolKind::Fetch => Some(Capability::Network),
        _ => None,
    }
}

/// The answer to a permission request: allow once when the call's kind is
/// within the grants, otherwise reject once (or cancel when the agent
/// offered neither).
fn decide(
    request: &RequestPermissionRequest,
    grants: Option<&std::collections::BTreeSet<Capability>>,
) -> RequestPermissionOutcome {
    let kind = request.tool_call.fields.kind.unwrap_or_default();
    let allowed = grants.is_some_and(|grants| {
        kind == ToolKind::Think || needs(kind).is_some_and(|need| grants.contains(&need))
    });
    let wanted = if allowed {
        PermissionOptionKind::AllowOnce
    } else {
        PermissionOptionKind::RejectOnce
    };
    // An allow the agent did not offer once becomes a refusal: nothing is
    // remembered past this call.
    let pick = |kind| request.options.iter().find(|option| option.kind == kind);
    pick(wanted)
        .or_else(|| pick(PermissionOptionKind::RejectOnce))
        .map(|option| {
            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                option.option_id.clone(),
            ))
        })
        .unwrap_or(RequestPermissionOutcome::Cancelled)
}

/// Redact credential-shaped text, collapse whitespace/newlines into single
/// spaces, and bound the result to `max_chars` characters.
fn redact_short(text: &str, max_chars: usize) -> String {
    let redacted = a206_leak_scan::redact(text).map_or_else(|| text.to_owned(), |r| r.text);
    let collapsed = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(max_chars).collect()
}

/// An activity line for a tool call: the agent's title for it, with
/// credential-shaped text removed and its length bounded, since it is kept
/// in the conversation's activity history.
fn activity(label: &str, title: &str) -> String {
    format!("{label}: {}", redact_short(title, 200))
}

/// Stable short label for a `SessionUpdate` variant for diagnostics.
fn session_update_kind(update: &SessionUpdate) -> &'static str {
    match update {
        SessionUpdate::UserMessageChunk(_) => "user_message_chunk",
        SessionUpdate::AgentMessageChunk(_) => "agent_message_chunk",
        SessionUpdate::AgentThoughtChunk(_) => "agent_thought_chunk",
        SessionUpdate::ToolCall(_) => "tool_call",
        SessionUpdate::ToolCallUpdate(_) => "tool_call_update",
        SessionUpdate::Plan(_) => "plan",
        SessionUpdate::AvailableCommandsUpdate(_) => "available_commands_update",
        SessionUpdate::CurrentModeUpdate(_) => "current_mode_update",
        SessionUpdate::ConfigOptionUpdate(_) => "config_option_update",
        SessionUpdate::SessionInfoUpdate(_) => "session_info_update",
        SessionUpdate::UsageUpdate(_) => "usage_update",
        SessionUpdate::Notice(_) => "notice",
        SessionUpdate::CompactionUpdate(_) => "compaction_update",
        SessionUpdate::CompactionSummaryChunk(_) => "compaction_summary_chunk",
        _ => "other",
    }
}

const MAX_UPDATE_KINDS: usize = 16;
const MAX_TRACKED_TOOLS: usize = 64;

#[derive(Default, Clone)]
struct ToolSummary {
    label: Option<String>,
    kind: Option<ToolKind>,
    status: Option<ToolCallStatus>,
}

impl ToolSummary {
    fn format(&self, fallback_id: &str) -> String {
        let label = self
            .label
            .clone()
            .unwrap_or_else(|| redact_short(fallback_id, 64));
        match (self.kind, self.status) {
            (Some(kind), Some(status)) => format!("{label} ({kind:?}, {status:?})"),
            (None, Some(status)) => format!("{label} ({status:?})"),
            (Some(kind), None) => format!("{label} ({kind:?})"),
            (None, None) => label,
        }
    }
}

fn non_empty_redacted(value: Option<&str>, max_chars: usize) -> Option<String> {
    value
        .filter(|s| !s.trim().is_empty())
        .map(|s| redact_short(s, max_chars))
        .filter(|s| !s.is_empty())
}

#[derive(Default)]
struct Output {
    session: Option<SessionId>,
    text: String,
    reasoning_bytes: usize,
    reasoning_shortened: bool,
    cost: Option<f64>,
    stop_reason: Option<StopReason>,
    message_chunks: usize,
    non_text_chunks: usize,
    thought_chunks: usize,
    tool_calls: usize,
    tool_call_updates: usize,
    notices: usize,
    other_updates: usize,
    other_update_kinds: Vec<&'static str>,
    tools: std::collections::HashMap<String, ToolSummary>,
    last_tool: Option<String>,
    last_permission_refusal: Option<String>,
    last_notice: Option<String>,
}

impl Output {
    fn take_reasoning_delta(&mut self, chunk: &str) -> Option<(String, bool)> {
        take_reasoning_delta(
            &mut self.reasoning_bytes,
            &mut self.reasoning_shortened,
            chunk,
        )
    }

    fn record_update_kind(&mut self, kind: &'static str) {
        if self.other_update_kinds.len() < MAX_UPDATE_KINDS
            && !self.other_update_kinds.contains(&kind)
        {
            self.other_update_kinds.push(kind);
        }
    }

    fn merge_tool(
        &mut self,
        id: &str,
        label: Option<String>,
        kind: Option<ToolKind>,
        status: Option<ToolCallStatus>,
    ) -> String {
        if self.tools.contains_key(id) || self.tools.len() < MAX_TRACKED_TOOLS {
            let entry = self.tools.entry(id.to_owned()).or_default();
            if label.is_some() {
                entry.label = label;
            }
            if kind.is_some() {
                entry.kind = kind;
            }
            if status.is_some() {
                entry.status = status;
            }
            return entry.format(id);
        }
        ToolSummary {
            label,
            kind,
            status,
        }
        .format(id)
    }

    fn record_tool_call(&mut self, tool: &agent_client_protocol::schema::v1::ToolCall) {
        let id = tool.tool_call_id.0.as_ref();
        let label = non_empty_redacted(tool.name.as_deref(), 120)
            .or_else(|| non_empty_redacted(Some(tool.title.as_str()), 120));
        let summary = self.merge_tool(id, label, Some(tool.kind), Some(tool.status));
        self.last_tool = Some(summary);
    }

    fn record_tool_call_update(&mut self, update: &ToolCallUpdate) -> Option<String> {
        // Record only structural tool metadata (name/title, kind, status),
        // never raw `update.fields.content` tool output which may hold
        // unrecognized plain-text credentials.
        let id = update.tool_call_id.0.as_ref();
        let label = non_empty_redacted(update.fields.name.as_deref(), 120)
            .or_else(|| non_empty_redacted(update.fields.title.as_deref(), 120));
        let summary = self.merge_tool(id, label, update.fields.kind, update.fields.status);
        let failed =
            (update.fields.status == Some(ToolCallStatus::Failed)).then(|| summary.clone());
        self.last_tool = Some(summary);
        failed
    }

    fn record_permission_refusal(
        &mut self,
        request: &RequestPermissionRequest,
        outcome: &RequestPermissionOutcome,
        grants: Option<&std::collections::BTreeSet<Capability>>,
        context: Option<GrantContext>,
    ) {
        let refused = match outcome {
            RequestPermissionOutcome::Cancelled => Some("cancelled"),
            RequestPermissionOutcome::Selected(selected) => request
                .options
                .iter()
                .find(|option| option.option_id == selected.option_id)
                .filter(|option| {
                    matches!(
                        option.kind,
                        PermissionOptionKind::RejectOnce | PermissionOptionKind::RejectAlways
                    )
                })
                .map(|_| "rejected"),
            _ => None,
        };
        let Some(reason) = refused else {
            return;
        };
        let kind = request.tool_call.fields.kind.unwrap_or_default();
        let name = request
            .tool_call
            .fields
            .name
            .as_deref()
            .filter(|name| !name.trim().is_empty())
            .or_else(|| {
                request
                    .tool_call
                    .fields
                    .title
                    .as_deref()
                    .filter(|title| !title.trim().is_empty())
            })
            .map(|value| redact_short(value, 120))
            .unwrap_or_else(|| redact_short(request.tool_call.tool_call_id.0.as_ref(), 64));
        let mut refusal = format!("{name} ({kind:?}, {reason})");
        // Name the grant the call needed, so the user knows what to change:
        // the agent itself is only told no.
        let missing = grants.and_then(|grants| needs(kind).filter(|need| !grants.contains(need)));
        if let Some(need) = missing {
            refusal.push_str(&format!(
                ": this conversation isn't granted “{}”",
                need.label()
            ));
            if let Some(context) = context {
                refusal.push_str(&format!(" ({})", grant_hint(need, context)));
            }
        }
        self.last_permission_refusal = Some(refusal);
    }

    fn empty_detail(&self) -> Option<String> {
        if let Some(refusal) = &self.last_permission_refusal {
            return Some(format!("permission refused for {refusal}"));
        }
        if let Some(notice) = &self.last_notice {
            return Some(format!("notice: {notice}"));
        }
        if let Some(tool) = &self.last_tool {
            return Some(format!("last tool call: {tool}"));
        }
        None
    }
}

/// Deliver an accepted ACP reasoning delta without holding the `Output` lock,
/// awaiting channel capacity so neither deltas nor the truncation signal are
/// silently dropped when the progress queue is full.
async fn send_reasoning_delta(
    progress: &tokio::sync::mpsc::Sender<Progress>,
    text: String,
    shortened: bool,
) {
    progress
        .send(Progress::Reasoning { text, shortened })
        .await
        .ignore();
}

/// Cap a single reasoning chunk against `used` so each `Progress::Reasoning`
/// event carries only the newly accepted UTF-8 delta (matching native
/// providers and `PartialReply::update`), signalling `shortened` when the
/// 128 KiB reasoning cap is hit.
fn take_reasoning_delta(
    used: &mut usize,
    already_shortened: &mut bool,
    chunk: &str,
) -> Option<(String, bool)> {
    const REASONING_LIMIT: usize = 128 * 1024;
    if *already_shortened {
        return None;
    }
    let remaining = REASONING_LIMIT.saturating_sub(*used);
    if chunk.len() <= remaining {
        *used += chunk.len();
        return (!chunk.is_empty()).then(|| (chunk.to_owned(), false));
    }
    let mut cut = remaining;
    while cut > 0 && !chunk.is_char_boundary(cut) {
        cut -= 1;
    }
    *used += cut;
    *already_shortened = true;
    Some((chunk[..cut].to_owned(), true))
}
pub async fn run(
    process: &mut Process,
    session_options: Session,
    input: &str,
    images: &[Encoded],
    progress: mpsc::Sender<Progress>,
) -> Result<(String, Usage)> {
    let (Some(writer), Some(reader)) = (process.child.stdin.take(), process.child.stdout.take())
    else {
        return Err(BackendError::Closed);
    };
    let reader = tokio::io::BufReader::new(reader);
    let incoming =
        futures_util::stream::try_unfold((reader, 0usize), async |(mut reader, mut count)| {
            let line = rpc::read(&mut reader).await?;
            let Some(line) = line else {
                return Ok(None);
            };
            count += line.len();
            if count > 32 * 1024 * 1024 {
                return Err(std::io::Error::other("ACP agent exceeded its output limit"));
            }
            Ok(Some((line, (reader, count))))
        });
    let outgoing = futures_util::sink::unfold(writer, async |mut writer, line: String| {
        rpc::write(&mut writer, line).await?;
        Ok::<_, std::io::Error>(writer)
    });
    let output = Arc::new(Mutex::new(Output::default()));
    let permissions_output = output.clone();
    let notifications = output.clone();
    let session_output = output.clone();
    let Session {
        label,
        meta,
        approve_within,
        grant_context,
    } = session_options;
    let activity_label = label.clone();
    let prompt_label = label.clone();
    let cwd = process.cwd.clone();
    let input = input.to_owned();
    let images = images.to_vec();
    Client
        .builder()
        .name("Agent 206")
        .on_receive_request(
            async move |request: RequestPermissionRequest, responder, _connection| {
                // The OS sandbox confines whatever is approved to the
                // thread's grants; a request outside them is refused.
                let outcome = decide(&request, approve_within.as_ref());
                if let Ok(mut output) = permissions_output.lock() {
                    output.record_permission_refusal(
                        &request,
                        &outcome,
                        approve_within.as_ref(),
                        grant_context,
                    );
                }
                responder.respond(RequestPermissionResponse::new(outcome))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            async move |notification: SessionNotification, _connection| {
                let reasoning = {
                    let mut output = notifications.lock().map_err(|_| Error::internal_error())?;
                    if output.session.as_ref() != Some(&notification.session_id) {
                        return Ok(());
                    }
                    match notification.update {
                        SessionUpdate::AgentMessageChunk(chunk) => {
                            if let ContentBlock::Text(text) = chunk.content {
                                output.message_chunks += 1;
                                if output.text.len() + text.text.len() > 128 * 1024 {
                                    return Err(Error::internal_error()
                                        .data("Backend message exceeds the conversation limit"));
                                }
                                output.text.push_str(&text.text);
                                // Progress is advisory: a full or closed channel only drops an update.
                                progress
                                    .try_send(Progress::Text(output.text.clone()))
                                    .ignore();
                            } else {
                                output.non_text_chunks += 1;
                            }
                            None
                        }
                        SessionUpdate::AgentThoughtChunk(chunk) => {
                            output.thought_chunks += 1;
                            if let ContentBlock::Text(text) = chunk.content {
                                output.take_reasoning_delta(&text.text)
                            } else {
                                None
                            }
                        }
                        SessionUpdate::ToolCall(tool) => {
                            output.tool_calls += 1;
                            output.record_tool_call(&tool);
                            // Progress is advisory: a full or closed channel only drops an update.
                            progress
                                .try_send(Progress::Activity(activity(
                                    &activity_label,
                                    &tool.title,
                                )))
                                .ignore();
                            None
                        }
                        SessionUpdate::ToolCallUpdate(update) => {
                            output.tool_call_updates += 1;
                            output.record_update_kind("tool_call_update");
                            if let Some(failed) = output.record_tool_call_update(&update) {
                                // Progress is advisory: a full or closed channel only drops an update.
                                progress
                                    .try_send(Progress::Activity(activity(
                                        &activity_label,
                                        &failed,
                                    )))
                                    .ignore();
                            }
                            None
                        }
                        SessionUpdate::Notice(notice) => {
                            output.notices += 1;
                            let summary = match notice.description.as_deref() {
                                Some(desc) if !desc.trim().is_empty() => {
                                    format!("{} — {}", notice.title, desc)
                                }
                                _ => notice.title,
                            };
                            output.last_notice = Some(redact_short(&summary, 200));
                            progress
                                .try_send(Progress::Activity(activity(&activity_label, &summary)))
                                .ignore();
                            None
                        }
                        SessionUpdate::UsageUpdate(usage) => {
                            // ACP context-used is not request input usage. Preserve that distinction.
                            output.cost = usage
                                .cost
                                .filter(|cost| cost.currency == "USD")
                                .map(|cost| cost.amount)
                                .filter(|cost| cost.is_finite() && *cost >= 0.0);
                            None
                        }
                        other => {
                            output.other_updates += 1;
                            output.record_update_kind(session_update_kind(&other));
                            None
                        }
                    }
                };
                if let Some((text, shortened)) = reasoning {
                    send_reasoning_delta(&progress, text, shortened).await;
                }
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(
            Lines::new(Box::pin(outgoing), Box::pin(incoming)),
            async move |connection| {
                let initialized = connection
                    .send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await?;
                if initialized.protocol_version != ProtocolVersion::V1 {
                    return Err(Error::internal_error().data("Unsupported ACP protocol"));
                }
                let mut request = NewSessionRequest::new(cwd);
                if let Some(meta) = meta {
                    request = request.meta(meta);
                }
                let session = connection.send_request(request).block_task().await?;
                session_output
                    .lock()
                    .map_err(|_| Error::internal_error())?
                    .session = Some(session.session_id.clone());
                let accepts = initialized.agent_capabilities.prompt_capabilities.image;
                let response = connection
                    .send_request(PromptRequest::new(
                        session.session_id,
                        prompt_blocks(input, &images, accepts, &prompt_label),
                    ))
                    .block_task()
                    .await?;
                session_output
                    .lock()
                    .map_err(|_| Error::internal_error())?
                    .stop_reason = Some(response.stop_reason);
                if response.stop_reason != StopReason::EndTurn
                    && response.stop_reason != StopReason::MaxTokens
                {
                    return Err(Error::internal_error().data("The agent did not complete the turn"));
                }
                Ok(())
            },
        )
        .await
        .map_err(|source| {
            if source.code == ErrorCode::AuthRequired {
                BackendError::SignInRequired {
                    agent: label.clone(),
                }
            } else {
                BackendError::Acp {
                    agent: label.clone(),
                    source: Box::new(source),
                }
            }
        })?;
    let output = output.lock().map_err(|_| BackendError::Poisoned)?;
    let detail = output
        .text
        .is_empty()
        .then(|| output.empty_detail())
        .flatten();
    if output.text.is_empty() {
        tracing::warn!(
            agent = %label,
            stop_reason = ?output.stop_reason,
            message_chunks = output.message_chunks,
            non_text_chunks = output.non_text_chunks,
            thought_chunks = output.thought_chunks,
            tool_calls = output.tool_calls,
            tool_call_updates = output.tool_call_updates,
            notices = output.notices,
            other_updates = output.other_updates,
            other_update_kinds = ?output.other_update_kinds,
            last_tool = ?output.last_tool,
            last_permission_refusal = ?output.last_permission_refusal,
            last_notice = ?output.last_notice,
            "ACP agent completed without a text response"
        );
    }
    check(
        !output.text.is_empty(),
        BackendError::Empty {
            backend: label,
            detail,
            blocked_hosts: Vec::new(),
        },
    )?;
    Ok((
        output.text.clone(),
        Usage {
            input_tokens: None,
            output_tokens: None,
            cost: output.cost,
        },
    ))
}
/// The blocks of an ACP prompt: the transcript, then each image when the
/// agent advertises image prompts; otherwise the transcript names them as
/// not sent.
fn prompt_blocks(
    mut text: String,
    images: &[Encoded],
    accepts: bool,
    label: &str,
) -> Vec<ContentBlock> {
    if !accepts {
        for image in images {
            text.push_str(&format!(
                "\n[Image {:?} was attached but is not sent: {label} does not accept images.]",
                image.name
            ));
        }
        return vec![text.into()];
    }
    let mut blocks = vec![text.into()];
    blocks.extend(
        images
            .iter()
            .map(|image| ContentBlock::Image(ImageContent::new(image.base64.clone(), image.mime))),
    );
    blocks
}
#[cfg(test)]
mod tests {
    use super::*;
    fn asking(kind: ToolKind, offered: &[PermissionOptionKind]) -> RequestPermissionRequest {
        let options = offered
            .iter()
            .map(|kind| PermissionOption::new(uuid::Uuid::new_v4().to_string(), "option", *kind))
            .collect();
        RequestPermissionRequest::new(
            uuid::Uuid::new_v4().to_string(),
            ToolCallUpdate::new(
                uuid::Uuid::new_v4().to_string(),
                ToolCallUpdateFields::new().kind(kind),
            ),
            options,
        )
    }
    fn chosen(
        request: &RequestPermissionRequest,
        outcome: RequestPermissionOutcome,
    ) -> Option<PermissionOptionKind> {
        match outcome {
            RequestPermissionOutcome::Selected(selected) => request
                .options
                .iter()
                .find(|option| option.option_id == selected.option_id)
                .map(|option| option.kind),
            _ => None,
        }
    }
    #[test]
    fn permission_requests_are_allowed_only_within_the_grants() {
        use PermissionOptionKind::*;
        let offered = [AllowAlways, AllowOnce, RejectOnce, RejectAlways];
        let grants: std::collections::BTreeSet<_> =
            [Capability::ReadWorkspace, Capability::Execute].into();
        for (kind, expected) in [
            (ToolKind::Read, AllowOnce),
            (ToolKind::Search, AllowOnce),
            (ToolKind::Execute, AllowOnce),
            (ToolKind::Think, AllowOnce),
            (ToolKind::Edit, RejectOnce),
            (ToolKind::Delete, RejectOnce),
            (ToolKind::Fetch, RejectOnce),
            (ToolKind::SwitchMode, RejectOnce),
            (ToolKind::Other, RejectOnce),
        ] {
            let request = asking(kind, &offered);
            assert_eq!(
                chosen(&request, decide(&request, Some(&grants))),
                Some(expected),
                "{kind:?}"
            );
        }
        // Given its tools up front, an agent is refused every request.
        let request = asking(ToolKind::Read, &offered);
        assert_eq!(chosen(&request, decide(&request, None)), Some(RejectOnce));
        // Never "always": nothing is remembered past this call.
        let request = asking(ToolKind::Read, &[AllowAlways, RejectOnce]);
        assert_eq!(
            chosen(&request, decide(&request, Some(&grants))),
            Some(RejectOnce)
        );
        // With no option to choose, the request is cancelled.
        let request = asking(ToolKind::Edit, &[AllowOnce]);
        assert!(matches!(
            decide(&request, Some(&grants)),
            RequestPermissionOutcome::Cancelled
        ));
    }
    fn images() -> Vec<Encoded> {
        ["image/jpeg", "image/gif"]
            .into_iter()
            .map(|mime| Encoded {
                name: uuid::Uuid::new_v4().to_string(),
                mime,
                base64: uuid::Uuid::new_v4().simple().to_string(),
            })
            .collect()
    }
    #[test]
    fn images_follow_the_transcript_when_the_agent_accepts_them() {
        let text = uuid::Uuid::new_v4().to_string();
        let images = images();
        let blocks = prompt_blocks(text.clone(), &images, true, "agent");
        assert_eq!(blocks.len(), 3);
        assert!(matches!(&blocks[0], ContentBlock::Text(block) if block.text == text));
        for (block, image) in blocks[1..].iter().zip(&images) {
            let ContentBlock::Image(block) = block else {
                panic!("expected an image block");
            };
            assert_eq!(block.data, image.base64);
            assert_eq!(block.mime_type, image.mime);
        }
    }
    #[test]
    fn an_agent_without_image_prompts_learns_the_images_were_not_sent() {
        let text = uuid::Uuid::new_v4().to_string();
        let images = images();
        let blocks = prompt_blocks(text.clone(), &images, false, "agent");
        let [ContentBlock::Text(block)] = blocks.as_slice() else {
            panic!("expected one text block");
        };
        assert!(block.text.starts_with(&text));
        for image in &images {
            assert!(block.text.contains(&format!("{:?}", image.name)));
            assert!(!block.text.contains(&image.base64));
        }
    }

    #[test]
    fn reasoning_deltas_never_duplicate_and_respect_the_size_cap() {
        let mut used = 0;
        let mut shortened = false;
        let mut accumulated = String::new();
        for chunk in ["First. ", "Second."] {
            let (delta, cut) = take_reasoning_delta(&mut used, &mut shortened, chunk).unwrap();
            assert!(!cut);
            accumulated.push_str(&delta);
        }
        assert_eq!(accumulated, "First. Second.");
        assert_eq!(used, accumulated.len());
        assert!(!shortened);

        // Exceeding the 128 KiB cap returns only the remaining UTF-8 prefix,
        // signals truncation once, and suppresses further chunks.
        let big = "é".repeat(70_000); // 140,000 bytes, 2-byte UTF-8 chars
        let (delta, cut) = take_reasoning_delta(&mut used, &mut shortened, &big).unwrap();
        assert!(cut);
        assert!(shortened);
        assert!(used <= 128 * 1024);
        assert_eq!(used, accumulated.len() + delta.len());
        assert!(take_reasoning_delta(&mut used, &mut shortened, "more").is_none());
    }

    #[tokio::test]
    async fn reasoning_deltas_and_truncation_survive_full_progress_queue() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        // Fill the single queue slot with an advisory activity update first.
        tx.try_send(Progress::Activity("busy".into())).unwrap();

        let producer = tokio::spawn(async move {
            let mut used = 0;
            let mut shortened = false;
            let big = "a".repeat(128 * 1024 + 32);
            for chunk in ["part-1 ", "part-2 ", big.as_str()] {
                if let Some((delta, cut)) = take_reasoning_delta(&mut used, &mut shortened, chunk) {
                    send_reasoning_delta(&tx, delta, cut).await;
                }
            }
        });

        // Drain the channel slowly; every accepted reasoning delta and the
        // final truncation flag must still arrive intact.
        let mut collected = String::new();
        let mut saw_shortened = false;
        while let Some(item) = rx.recv().await {
            if let Progress::Reasoning { text, shortened } = item {
                collected.push_str(&text);
                saw_shortened |= shortened;
            }
        }
        producer.await.unwrap();
        assert!(collected.starts_with("part-1 part-2 "));
        assert_eq!(collected.len(), 128 * 1024);
        assert!(saw_shortened);
    }

    #[test]
    fn empty_detail_prioritizes_refusal_notice_and_tool_and_redacts_secrets() {
        let mut output = Output::default();
        assert_eq!(output.empty_detail(), None);

        // Announce a named tool call, then send a failure update that omits
        // name/title and carries a plain-text password in tool content.
        // Diagnostics must keep the original tool name and never copy content.
        let call_id = format!("call-{}", uuid::Uuid::new_v4().simple());
        let plain_password = format!("pw-{}", uuid::Uuid::new_v4().simple());
        let tool_call =
            agent_client_protocol::schema::v1::ToolCall::new(call_id.clone(), "read file")
                .name("read_file")
                .kind(ToolKind::Read)
                .status(ToolCallStatus::InProgress);
        output.record_tool_call(&tool_call);

        let update = ToolCallUpdate::new(
            call_id.clone(),
            ToolCallUpdateFields::new()
                .status(ToolCallStatus::Failed)
                .content(vec![ToolCallContent::from(format!(
                    "login failed with password {plain_password}"
                ))]),
        );
        let failed = output
            .record_tool_call_update(&update)
            .expect("failed status emits activity summary");
        assert!(failed.contains("read_file"), "{failed}");
        assert!(failed.contains("Read"), "{failed}");
        assert!(failed.contains("Failed"), "{failed}");
        assert!(
            !failed.contains(&call_id),
            "must keep name over id: {failed}"
        );
        assert!(
            !failed.contains(&plain_password),
            "tool output content must never enter diagnostics: {failed}"
        );
        assert_eq!(
            output.empty_detail().as_deref(),
            Some("last tool call: read_file (Read, Failed)")
        );

        let token = format!("sk-{}", uuid::Uuid::new_v4().simple().to_string().repeat(2));
        output.last_notice = Some(redact_short(&format!("rate limit\nfor {token}"), 200));
        let notice_detail = output.empty_detail().unwrap();
        assert!(notice_detail.starts_with("notice: rate limit for "));
        assert!(
            !notice_detail.contains(&token),
            "secret token must be redacted"
        );
        assert!(!notice_detail.contains('\n'), "newlines must be collapsed");

        let request = asking(ToolKind::Edit, &[PermissionOptionKind::RejectOnce]);
        let outcome = decide(&request, Some(&std::collections::BTreeSet::new()));
        output.record_permission_refusal(
            &request,
            &outcome,
            Some(&std::collections::BTreeSet::new()),
            Some(GrantContext {
                mode: Mode::Plan,
                project: true,
            }),
        );
        let refusal_detail = output.empty_detail().unwrap();
        assert!(
            refusal_detail.starts_with("permission refused for "),
            "{refusal_detail}"
        );
        assert!(
            refusal_detail.contains(
                "Edit, rejected): this conversation isn't granted “Edit project files” \
                 (Plan mode doesn't allow it"
            ),
            "{refusal_detail}"
        );

        // An agent given its tools up front names no grant.
        let request = asking(ToolKind::Execute, &[PermissionOptionKind::RejectOnce]);
        let outcome = decide(&request, None);
        output.record_permission_refusal(&request, &outcome, None, None);
        let refusal_detail = output.empty_detail().unwrap();
        assert!(
            refusal_detail.ends_with("(Execute, rejected)"),
            "{refusal_detail}"
        );
    }

    #[test]
    fn a_refused_grant_names_only_a_fix_that_would_work() {
        let code = |project| GrantContext {
            mode: Mode::Code,
            project,
        };
        let plan = GrantContext {
            mode: Mode::Plan,
            project: true,
        };
        assert_eq!(
            grant_hint(Capability::Network, code(true)),
            "an ACP agent's tool calls can't be granted it"
        );
        assert_eq!(
            grant_hint(Capability::Execute, code(false)),
            "only a project conversation can have it"
        );
        assert!(grant_hint(Capability::Execute, plan).starts_with("Plan mode doesn't allow it"),);
        assert!(grant_hint(Capability::Execute, code(true)).contains("isn't trusted"));
        assert_eq!(
            grant_hint(Capability::WriteWorkspace, code(true)),
            "tick it in the conversation's details"
        );
    }

    #[test]
    fn session_update_kind_classifies_standard_variants() {
        assert_eq!(
            session_update_kind(&SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                uuid::Uuid::new_v4().to_string(),
                ToolCallUpdateFields::new(),
            ))),
            "tool_call_update"
        );
        assert_eq!(
            session_update_kind(&SessionUpdate::AvailableCommandsUpdate(
                AvailableCommandsUpdate::new(Vec::new()),
            )),
            "available_commands_update"
        );
        assert_eq!(
            session_update_kind(&SessionUpdate::CurrentModeUpdate(CurrentModeUpdate::new(
                "default"
            ))),
            "current_mode_update"
        );
        assert_eq!(
            session_update_kind(&SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(
                Vec::new()
            ),)),
            "config_option_update"
        );
        assert_eq!(
            session_update_kind(&SessionUpdate::SessionInfoUpdate(SessionInfoUpdate::new())),
            "session_info_update"
        );
        assert_eq!(
            session_update_kind(&SessionUpdate::Plan(Plan::new(Vec::new()))),
            "plan"
        );
    }
}
