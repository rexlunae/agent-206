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

/// An activity line for a tool call: the agent's title for it, with
/// credential-shaped text removed and its length bounded, since it is kept
/// in the conversation's activity history.
fn activity(label: &str, title: &str) -> String {
    let title = a206_leak_scan::redact(title).map_or_else(|| title.to_owned(), |r| r.text);
    let title: String = title.chars().take(200).collect();
    format!("{label}: {title}")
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
    notices: usize,
    other_updates: usize,
}

impl Output {
    fn take_reasoning_delta(&mut self, chunk: &str) -> Option<(String, bool)> {
        take_reasoning_delta(
            &mut self.reasoning_bytes,
            &mut self.reasoning_shortened,
            chunk,
        )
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
    let notifications = output.clone();
    let session_output = output.clone();
    let Session {
        label,
        meta,
        approve_within,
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
                responder.respond(RequestPermissionResponse::new(decide(
                    &request,
                    approve_within.as_ref(),
                )))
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
                            // Progress is advisory: a full or closed channel only drops an update.
                            progress
                                .try_send(Progress::Activity(activity(
                                    &activity_label,
                                    &tool.title,
                                )))
                                .ignore();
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
                        _ => {
                            output.other_updates += 1;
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
    if output.text.is_empty() {
        tracing::warn!(
            agent = %label,
            stop_reason = ?output.stop_reason,
            message_chunks = output.message_chunks,
            non_text_chunks = output.non_text_chunks,
            thought_chunks = output.thought_chunks,
            tool_calls = output.tool_calls,
            notices = output.notices,
            other_updates = output.other_updates,
            "ACP agent completed without a text response"
        );
    }
    check(
        !output.text.is_empty(),
        BackendError::Empty {
            backend: label,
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
}
