//! Agent 206 as an ACP agent: an editor such as Zed drives one existing
//! conversation over the Agent Client Protocol (v1, official SDK).
//!
//! The editor's prompt becomes a message in the conversation; the reply
//! streams back as it grows, with reasoning as thoughts and each tool call
//! as an ACP tool call whose status follows the gateway's. A call waiting
//! for approval is put to the editor as a permission request and its answer
//! returned to the gateway with the call's digest, so it decides only that
//! exact call. The conversation's grants, mode and backend still bound
//! everything; the editor gets no filesystem, terminal or MCP authority.
use a206_core::{
    ApprovalDecision, ApprovalRequest, Command, EventKind, Id, ImageAttachment, Reply, Role,
    RunState, TextAttachment, Thread, ToolCallState,
};
use agent_client_protocol::schema::{ProtocolVersion, v1::*};
use agent_client_protocol::{Agent, ConnectTo, Stdio};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

/// The ACP connection failed or closed with an error.
#[derive(Debug, thiserror::Error)]
#[error("ACP connection failed")]
pub struct AcpError(#[source] agent_client_protocol::Error);

/// How often a running prompt looks for changes to its conversation.
const POLL: Duration = Duration::from_millis(150);
/// The most tool output one update carries to the editor.
const MAX_OUTPUT: usize = 64 * 1024;
/// The longest attachment name the gateway takes.
const MAX_NAME: usize = 255;

/// What the ACP agent needs of a gateway: its commands. `None` means the
/// gateway could not be reached.
pub trait Gateway: Clone + Send + Sync + 'static {
    fn call(&self, body: Command) -> impl Future<Output = Option<Reply>> + Send;
}

impl Gateway for crate::client::Client {
    async fn call(&self, body: Command) -> Option<Reply> {
        match crate::client::Client::call(self, body).await {
            Ok(reply) => Some(reply),
            Err(error) => {
                tracing::warn!(%error, "gateway request from the ACP agent failed");
                None
            }
        }
    }
}

/// Serve `thread` to the editor on this process's standard streams.
pub async fn serve(client: crate::client::Client, thread: Id) -> Result<(), AcpError> {
    serve_on(client, thread, Stdio::new()).await
}

/// Serve `thread` to the editor on `transport`.
pub async fn serve_on<G: Gateway>(
    gateway: G,
    thread: Id,
    transport: impl ConnectTo<Agent> + 'static,
) -> Result<(), AcpError> {
    // The launch command binds authority to a user-selected existing thread.
    let session = SessionId::new(thread.to_string());
    let for_new = session.clone();
    let for_prompt = session.clone();
    let for_cancel = session.clone();
    // Set when the editor cancels the current prompt, which may not have
    // reached the gateway yet.
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancel_prompt = cancelled.clone();
    Agent
        .builder()
        .name("Agent 206")
        .on_receive_request(
            async move |_request: InitializeRequest, responder, _connection| {
                responder.respond(
                    InitializeResponse::new(ProtocolVersion::V1).agent_capabilities(
                        AgentCapabilities::new().prompt_capabilities(
                            PromptCapabilities::new().image(true).embedded_context(true),
                        ),
                    ),
                )
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: NewSessionRequest, responder, _connection| {
                if !request.mcp_servers.is_empty() {
                    return responder.respond_with_error(
                        Error::invalid_params()
                            .data("MCP server installation must be approved in the application"),
                    );
                }
                responder.respond(NewSessionResponse::new(for_new.clone()))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: PromptRequest, responder, connection| {
                if request.session_id != for_prompt {
                    return responder.respond_with_error(Error::invalid_params());
                }
                // A prompt runs until its reply ends; the dispatch loop must
                // stay free for cancellation and permission answers.
                let gateway = gateway.clone();
                let session = for_prompt.clone();
                let task = connection.clone();
                cancelled.store(false, Ordering::SeqCst);
                let cancelled = cancelled.clone();
                connection.spawn(async move {
                    match prompt(
                        &gateway,
                        thread,
                        &session,
                        request.prompt,
                        &task,
                        &cancelled,
                    )
                    .await
                    {
                        Ok(stop) => responder.respond(PromptResponse::new(stop)),
                        Err(error) => responder.respond_with_error(error),
                    }
                })
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            async move |request: CancelNotification, _connection| {
                if request.session_id == for_cancel {
                    // The prompt stops its own run once it has seen the
                    // message that started it, and only that run: the app
                    // may have started another since.
                    cancel_prompt.store(true, Ordering::SeqCst);
                }
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_to(transport)
        .await
        .map_err(AcpError)
}

type Connection = agent_client_protocol::ConnectionTo<agent_client_protocol::Client>;

/// Send the editor's prompt and mirror the reply until it ends.
async fn prompt<G: Gateway>(
    gateway: &G,
    thread: Id,
    session: &SessionId,
    blocks: Vec<ContentBlock>,
    connection: &Connection,
    cancelled: &AtomicBool,
) -> Result<StopReason, Error> {
    let (text, attachments, images) = message(gateway, blocks).await?;
    let (mut cursor, before) = match gateway.call(Command::Snapshot).await {
        Some(Reply::Snapshot(snapshot)) => {
            let thread = snapshot
                .threads
                .iter()
                .find(|candidate| candidate.id == thread)
                .ok_or_else(|| Error::invalid_params().data("The conversation no longer exists"))?;
            (snapshot.last_event, Mirror::after(thread, &text))
        }
        _ => return Err(Error::internal_error().data("Gateway unavailable")),
    };
    let mut mirror = before;
    // Cancelled while the message was being prepared: it is never sent.
    if cancelled.load(Ordering::SeqCst) {
        return Ok(StopReason::Cancelled);
    }
    let mut stopped = false;
    let sending = tokio::spawn({
        let gateway = gateway.clone();
        async move {
            gateway
                .call(Command::Send {
                    thread,
                    text,
                    attachments,
                    images,
                })
                .await
        }
    });
    tokio::pin!(sending);
    let reply = loop {
        tokio::select! {
            reply = &mut sending => break reply.ok().flatten(),
            () = tokio::time::sleep(POLL) => {
                // Stop the run this prompt's message started, once the
                // message is in the conversation; the gateway refuses if
                // another run has started since.
                if cancelled.load(Ordering::SeqCst) && !stopped {
                    refresh(gateway, thread, session, &mut mirror, connection).await?;
                    if let Some(message) = mirror.ours {
                        stopped = true;
                        gateway.call(Command::CancelRunOf { thread, message }).await;
                    }
                }
                let (changed, activity) = match gateway.call(Command::Events { after: cursor }).await {
                    Some(Reply::Events(events)) => {
                        if let Some(last) = events.last() {
                            cursor = last.sequence;
                        }
                        changes(&events, thread)
                    }
                    // Fallen too far behind the journal: read everything again.
                    _ => (true, Vec::new()),
                };
                for title in activity {
                    notify(connection, session, SessionUpdate::AgentThoughtChunk(ContentChunk::new(format!("{title}\n").into())))?;
                }
                if changed {
                    cursor = refresh(gateway, thread, session, &mut mirror, connection)
                        .await?
                        .unwrap_or(cursor);
                }
            }
        }
    };
    // Whatever the reply added since the last look.
    refresh(gateway, thread, session, &mut mirror, connection).await?;
    match reply {
        Some(Reply::Thread(thread)) => match thread.state {
            RunState::Complete => Ok(StopReason::EndTurn),
            RunState::Cancelled => Ok(StopReason::Cancelled),
            _ => Err(Error::internal_error().data(
                thread
                    .error
                    .map(|error| error.message)
                    .unwrap_or_else(|| "The reply failed; inspect the conversation".into()),
            )),
        },
        Some(Reply::Error(error)) => Err(Error::internal_error().data(error.message)),
        _ => Err(Error::internal_error()
            .data("Gateway could not complete this prompt; inspect the conversation")),
    }
}

/// Read the conversation and pass on what changed; returns the journal
/// position it was read at.
async fn refresh<G: Gateway>(
    gateway: &G,
    thread: Id,
    session: &SessionId,
    mirror: &mut Mirror,
    connection: &Connection,
) -> Result<Option<u64>, Error> {
    let Some(Reply::Snapshot(snapshot)) = gateway.call(Command::Snapshot).await else {
        return Ok(None);
    };
    let Some(current) = snapshot.threads.iter().find(|t| t.id == thread) else {
        return Ok(Some(snapshot.last_event));
    };
    // The prompt's message is the first new one from the user with its
    // text; steering messages come after it.
    if mirror.ours.is_none() {
        mirror.ours = current
            .messages
            .iter()
            .find(|message| {
                message.role == Role::User
                    && !mirror.earlier.contains(&message.id)
                    && message.text == mirror.text
            })
            .map(|message| message.id);
    }
    for update in mirror.update(current) {
        notify(connection, session, update)?;
    }
    for approval in mirror.new_approvals(current) {
        ask(
            gateway.clone(),
            thread,
            session.clone(),
            approval,
            connection.clone(),
        )?;
    }
    Ok(Some(snapshot.last_event))
}

fn notify(
    connection: &Connection,
    session: &SessionId,
    update: SessionUpdate,
) -> Result<(), Error> {
    connection.send_notification(SessionNotification::new(session.clone(), update))
}

/// Whether `events` touch `thread`, and the backend activity they report.
fn changes(events: &[a206_core::Event], thread: Id) -> (bool, Vec<String>) {
    let mut changed = false;
    let mut activity = Vec::new();
    for event in events {
        match &event.kind {
            EventKind::ThreadChanged { id } if *id == thread => changed = true,
            EventKind::ApprovalRequested { thread: id, .. }
            | EventKind::ApprovalResolved { thread: id, .. }
            | EventKind::RunEnded { thread: id, .. }
                if *id == thread =>
            {
                changed = true
            }
            EventKind::BackendActivity { thread: id, title } if *id == thread => {
                activity.push(title.clone())
            }
            _ => {}
        }
    }
    (changed, activity)
}

/// Put a waiting call to the editor and answer the gateway with its choice.
fn ask<G: Gateway>(
    gateway: G,
    thread: Id,
    session: SessionId,
    approval: ApprovalRequest,
    connection: Connection,
) -> Result<(), Error> {
    let asking = connection.clone();
    connection.spawn(async move {
        let call = ToolCallUpdate::new(
            call_id(approval.message, &approval.call),
            ToolCallUpdateFields::new()
                .title(approval.tool.clone())
                .kind(kind(&approval.tool))
                .status(ToolCallStatus::Pending)
                .raw_input(arguments(&approval.arguments)),
        );
        let options = vec![
            PermissionOption::new("allow", "Allow", PermissionOptionKind::AllowOnce),
            PermissionOption::new("deny", "Deny", PermissionOptionKind::RejectOnce),
        ];
        let decision = match asking
            .send_request(RequestPermissionRequest::new(session, call, options))
            .block_task()
            .await
        {
            Ok(RequestPermissionResponse {
                outcome: RequestPermissionOutcome::Selected(selected),
                ..
            }) if selected.option_id.0.as_ref() == "allow" => ApprovalDecision::Approve,
            // Refused, dismissed, cancelled or unanswerable: the call does
            // not run.
            _ => ApprovalDecision::Deny,
        };
        // A call already decided elsewhere (the app) is refused here, which
        // changes nothing.
        gateway
            .call(Command::ResolveApproval {
                thread,
                approval: approval.id,
                digest: approval.digest,
                decision,
            })
            .await;
        Ok(())
    })
}

/// The editor's prompt as a conversation message: text, text resources as
/// attachments, linked resources named in the text, images staged.
async fn message<G: Gateway>(
    gateway: &G,
    blocks: Vec<ContentBlock>,
) -> Result<(String, Vec<TextAttachment>, Vec<ImageAttachment>), Error> {
    use base64::Engine as _;
    let mut text = Vec::new();
    let mut resources = Vec::new();
    let mut images = Vec::new();
    for block in blocks {
        match block {
            ContentBlock::Text(content) => text.push(content.text),
            ContentBlock::ResourceLink(link) => text.push(format!("[{}]({})", link.name, link.uri)),
            ContentBlock::Resource(resource) => match resource.resource {
                EmbeddedResourceResource::TextResourceContents(contents) => {
                    resources.push((contents.uri, contents.text))
                }
                _ => {
                    return Err(Error::invalid_params().data("Only text resources can be attached"));
                }
            },
            ContentBlock::Image(image) => {
                if images.len() == a206_core::MAX_IMAGES {
                    return Err(Error::invalid_params().data("Too many images"));
                }
                // Refused here, as the gateway would refuse it: an image
                // over the limit also cannot travel to the gateway at all.
                let too_large = || {
                    Error::invalid_params().data(format!(
                        "Images can be at most {} MiB",
                        a206_core::MAX_IMAGE_BYTES / (1024 * 1024)
                    ))
                };
                if image.data.len() > a206_core::MAX_IMAGE_BYTES.div_ceil(3) * 4 + 4 {
                    return Err(too_large());
                }
                let data = base64::engine::general_purpose::STANDARD
                    .decode(image.data.as_bytes())
                    .map_err(|_| Error::invalid_params().data("Image data is not base64"))?;
                if data.len() > a206_core::MAX_IMAGE_BYTES {
                    return Err(too_large());
                }
                let name = image
                    .uri
                    .as_deref()
                    .map_or_else(|| "image".to_owned(), |uri| name(uri, "image", 1));
                match gateway.call(Command::StageImage { name, data }).await {
                    Some(Reply::Image(image)) => images.push(image),
                    Some(Reply::Error(error)) => {
                        return Err(Error::invalid_params().data(error.message));
                    }
                    _ => return Err(Error::internal_error().data("Gateway unavailable")),
                }
            }
            _ => return Err(Error::invalid_params().data("Audio prompts are not supported")),
        }
    }
    let names = names(resources.iter().map(|(uri, _)| uri.as_str()));
    let attachments = resources
        .into_iter()
        .zip(names)
        .map(|((_, text), name)| TextAttachment::new(name, text))
        .collect();
    Ok((text.join("\n"), attachments, images))
}

/// What the editor has been shown of one prompt's reply.
#[derive(Debug, Default)]
struct Mirror {
    /// Messages that were already in the conversation.
    earlier: BTreeSet<Id>,
    /// Per new message: the text and reasoning sent so far.
    sent: BTreeMap<Id, (String, String)>,
    /// Per tool call: the state last reported.
    calls: BTreeMap<String, ToolCallState>,
    /// Approvals already put to the editor.
    asked: BTreeSet<Id>,
    /// The prompt's text, and the message it became once seen.
    text: String,
    ours: Option<Id>,
}

impl Mirror {
    /// Show only what comes after `thread`'s current messages and approvals.
    fn after(thread: &Thread, text: &str) -> Self {
        Self {
            text: text.to_owned(),
            earlier: thread.messages.iter().map(|message| message.id).collect(),
            asked: thread
                .approvals
                .iter()
                .map(|approval| approval.id)
                .collect(),
            ..Self::default()
        }
    }

    /// The updates that bring the editor up to `thread`.
    fn update(&mut self, thread: &Thread) -> Vec<SessionUpdate> {
        let mut updates = Vec::new();
        for message in &thread.messages {
            if self.earlier.contains(&message.id) || message.role != Role::Assistant {
                continue;
            }
            let (text, reasoning) = self.sent.entry(message.id).or_default();
            if let Some(more) = appended(reasoning, &message.reasoning) {
                updates.push(SessionUpdate::AgentThoughtChunk(ContentChunk::new(
                    more.into(),
                )));
            }
            if let Some(more) = appended(text, &message.text) {
                updates.push(SessionUpdate::AgentMessageChunk(ContentChunk::new(
                    more.into(),
                )));
            }
            for call in &message.tool_calls {
                let status = status(&call.state);
                let id = call_id(message.id, &call.id);
                match self.calls.insert(id.clone(), call.state) {
                    None => updates.push(SessionUpdate::ToolCall(
                        ToolCall::new(id, call.tool.clone())
                            .kind(kind(&call.tool))
                            .status(status)
                            .raw_input(arguments(&call.arguments))
                            .content(output(call)),
                    )),
                    Some(previous) if previous != call.state => {
                        updates.push(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                            id,
                            ToolCallUpdateFields::new()
                                .status(status)
                                .content(output(call)),
                        )))
                    }
                    Some(_) => {}
                }
            }
        }
        updates
    }

    /// Approvals the editor has not been asked about yet.
    fn new_approvals(&mut self, thread: &Thread) -> Vec<ApprovalRequest> {
        thread
            .approvals
            .iter()
            .filter(|approval| self.asked.insert(approval.id))
            .cloned()
            .collect()
    }
}

/// What `now` adds to what was `sent`, recording it as sent. Text that was
/// rewritten rather than extended cannot be taken back from the editor and
/// is left as shown.
fn appended(sent: &mut String, now: &str) -> Option<String> {
    let more = now.strip_prefix(sent.as_str())?;
    if more.is_empty() {
        return None;
    }
    let more = more.to_owned();
    sent.push_str(&more);
    Some(more)
}

fn status(state: &ToolCallState) -> ToolCallStatus {
    match state {
        ToolCallState::Requested | ToolCallState::AwaitingApproval => ToolCallStatus::Pending,
        ToolCallState::Running => ToolCallStatus::InProgress,
        ToolCallState::Succeeded => ToolCallStatus::Completed,
        _ => ToolCallStatus::Failed,
    }
}

/// The finished call's result, or why it failed, bounded.
fn output(call: &a206_core::ToolCall) -> Vec<ToolCallContent> {
    let text = call
        .output
        .clone()
        .or_else(|| call.error.as_ref().map(|error| error.message.clone()));
    let Some(mut text) = text else {
        return Vec::new();
    };
    if text.len() > MAX_OUTPUT {
        let mut end = MAX_OUTPUT;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("\n[output shortened]");
    }
    vec![ToolCallContent::from(text)]
}

/// The editor's ID for a call: providers may reuse their call IDs in
/// later rounds, and ACP needs one per call in the session.
fn call_id(message: Id, call: &str) -> String {
    format!("{message}/{call}")
}

/// A bounded attachment name from a resource's URI: its last `depth` path
/// segments (the file's name for 1, as the app names a chosen file), keeping
/// the end when it is too long.
fn name(uri: &str, fallback: &str, depth: usize) -> String {
    let path = uri.split(['?', '#']).next().unwrap_or_default();
    let path = path.split_once("://").map_or(path, |(_, rest)| rest);
    let segments: Vec<&str> = path
        .trim_end_matches('/')
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    let name = segments[segments.len().saturating_sub(depth)..].join("/");
    let name = name.trim();
    if name.is_empty() || name.ends_with(':') {
        return fallback.to_owned();
    }
    let mut start = name.len().saturating_sub(MAX_NAME);
    while !name.is_char_boundary(start) {
        start += 1;
    }
    name[start..].to_owned()
}

/// Names for attachments from these URIs: each file's name, with as many
/// parent directories as it takes to tell apart files that share one.
fn names<'a>(uris: impl Iterator<Item = &'a str>) -> Vec<String> {
    let uris: Vec<&str> = uris.collect();
    let mut depths = vec![1; uris.len()];
    loop {
        let names: Vec<String> = uris
            .iter()
            .zip(&depths)
            .map(|(uri, depth)| name(uri, "attachment", *depth))
            .collect();
        let mut deeper = false;
        for (index, own) in names.iter().enumerate() {
            let shared = names.iter().filter(|other| *other == own).count() > 1;
            // Deeper only while it still adds a directory.
            if shared && name(uris[index], "attachment", depths[index] + 1) != *own {
                depths[index] += 1;
                deeper = true;
            }
        }
        if !deeper {
            return names;
        }
    }
}

fn arguments(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or_else(|_| serde_json::Value::String(text.to_owned()))
}

/// The ACP kind an editor shows for a tool, from its name.
fn kind(tool: &str) -> ToolKind {
    let has = |words: &[&str]| words.iter().any(|word| tool.contains(word));
    if has(&["delete", "remove"]) {
        ToolKind::Delete
    } else if has(&["move", "rename"]) {
        ToolKind::Move
    } else if has(&["write", "edit", "patch", "commit", "stage"]) {
        ToolKind::Edit
    } else if has(&["exec", "command", "process"]) {
        ToolKind::Execute
    } else if has(&["web", "fetch", "http"]) {
        ToolKind::Fetch
    } else if has(&["search", "find"]) {
        ToolKind::Search
    } else if has(&["read", "list", "status", "diff", "log"]) {
        ToolKind::Read
    } else if has(&["plan", "think"]) {
        ToolKind::Think
    } else {
        ToolKind::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{CodingBackend, Event, Message, Mode, Settings, Snapshot};
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    fn call(id: &str, tool: &str, state: &str, output: Option<&str>) -> a206_core::ToolCall {
        serde_json::from_value(json!({
            "id": id, "tool": tool, "arguments": "{\"command\":\"ls\"}",
            "digest": format!("digest-{id}"), "state": state, "output": output,
        }))
        .unwrap()
    }

    /// A gateway whose one conversation replies by a script: reasoning, a
    /// reply in pieces, then a command that waits for approval.
    #[derive(Clone)]
    struct Scripted {
        state: Arc<Mutex<(Thread, u64, Vec<Event>)>>,
        decided: Arc<tokio::sync::Notify>,
        /// Held closed, image staging waits for it.
        staging: Option<Arc<tokio::sync::Notify>>,
        staged: Arc<Mutex<usize>>,
        cancels: Arc<Mutex<usize>>,
        /// The message that started the latest run.
        origin: Arc<Mutex<Option<Id>>>,
        /// The reply runs until it is cancelled.
        until_cancelled: bool,
        /// The reply ends, then the app starts a run before the reply
        /// reaches the editor.
        app_after: bool,
        decisions: Arc<Mutex<Vec<(Id, String, ApprovalDecision)>>>,
        sent: Arc<Mutex<Vec<Command>>>,
    }

    impl Scripted {
        fn new() -> Self {
            let mut thread = Thread::new("ACP".into(), Mode::Code);
            thread.messages.push(Message::new(
                Role::Assistant,
                "an earlier reply".into(),
                0,
                CodingBackend::Native,
            ));
            Self {
                state: Arc::new(Mutex::new((thread, 0, Vec::new()))),
                decided: Arc::default(),
                staging: None,
                staged: Arc::default(),
                cancels: Arc::default(),
                origin: Arc::default(),
                until_cancelled: false,
                app_after: false,
                decisions: Arc::default(),
                sent: Arc::default(),
            }
        }
        fn id(&self) -> Id {
            self.state.lock().unwrap().0.id
        }
        /// Change the conversation and journal it, as the gateway does.
        fn change(&self, edit: impl FnOnce(&mut Thread)) {
            let mut state = self.state.lock().unwrap();
            edit(&mut state.0);
            state.1 += 1;
            let event = Event {
                sequence: state.1,
                at: 0,
                kind: EventKind::ThreadChanged { id: state.0.id },
            };
            state.2.push(event);
        }
        async fn reply(&self, text: String) -> Reply {
            let message = Message::new(Role::User, text, 1, CodingBackend::Native);
            *self.origin.lock().unwrap() = Some(message.id);
            self.change(|thread| {
                thread.messages.push(message);
                thread.state = RunState::Running;
            });
            if self.app_after {
                self.change(|thread| thread.state = RunState::Complete);
                let ended = self.state.lock().unwrap().0.clone();
                let app = Message::new(Role::User, "from the app".into(), 2, CodingBackend::Native);
                *self.origin.lock().unwrap() = Some(app.id);
                self.change(|thread| {
                    thread.messages.push(app);
                    thread.state = RunState::Running;
                });
                tokio::time::sleep(POLL * 6).await;
                return Reply::Thread(Box::new(ended));
            }
            if self.until_cancelled {
                // The app steers the run; the same run goes on.
                self.change(|thread| {
                    thread.messages.push(Message::new(
                        Role::User,
                        "Focus on the client tests".into(),
                        2,
                        CodingBackend::Native,
                    ))
                });
                while *self.cancels.lock().unwrap() == 0 {
                    tokio::time::sleep(POLL / 3).await;
                }
                self.change(|thread| thread.state = RunState::Cancelled);
                return Reply::Thread(Box::new(self.state.lock().unwrap().0.clone()));
            }
            tokio::time::sleep(POLL * 2).await;
            let message = Message {
                reasoning: "Looking around".into(),
                text: "Hel".into(),
                ..Message::new(Role::Assistant, String::new(), 1, CodingBackend::Native)
            };
            let id = message.id;
            self.change(|thread| thread.messages.push(message));
            tokio::time::sleep(POLL * 2).await;
            fn edit(thread: &mut Thread, id: Id) -> &mut Message {
                thread.messages.iter_mut().find(|m| m.id == id).unwrap()
            }
            self.change(|thread| {
                let message = edit(thread, id);
                message.text = "Hello".into();
                message.tool_calls =
                    vec![call("call-1", "execute_command", "awaiting_approval", None)];
                thread.approvals.push(ApprovalRequest {
                    id: Id::new_v4(),
                    message: id,
                    call: "call-1".into(),
                    tool: "execute_command".into(),
                    arguments: "{\"command\":\"ls\"}".into(),
                    digest: "digest-call-1".into(),
                    capabilities: BTreeSet::new(),
                    requested_at: 1,
                });
            });
            self.decided.notified().await;
            let approved = self.decisions.lock().unwrap()[0].2 == ApprovalDecision::Approve;
            self.change(|thread| {
                thread.approvals.clear();
                let message = edit(thread, id);
                message.tool_calls = vec![if approved {
                    call("call-1", "execute_command", "succeeded", Some("README.md"))
                } else {
                    call("call-1", "execute_command", "denied", Some("refused"))
                }];
                message.text = "Hello world".into();
                thread.state = RunState::Complete;
            });
            Reply::Thread(Box::new(self.state.lock().unwrap().0.clone()))
        }
    }

    impl Gateway for Scripted {
        async fn call(&self, body: Command) -> Option<Reply> {
            match body {
                Command::Snapshot => {
                    let state = self.state.lock().unwrap();
                    let snapshot: Snapshot = serde_json::from_value(json!({
                        "settings": Settings::default(), "threads": [state.0],
                        "projects": [], "catalogs": [], "downloads": [], "plugins": [],
                        "last_event": state.1,
                    }))
                    .unwrap();
                    Some(Reply::Snapshot(Box::new(snapshot)))
                }
                Command::Events { after } => {
                    let state = self.state.lock().unwrap();
                    Some(Reply::Events(
                        state
                            .2
                            .iter()
                            .filter(|e| e.sequence > after)
                            .cloned()
                            .collect(),
                    ))
                }
                Command::StageImage { name, data } => {
                    if let Some(gate) = &self.staging {
                        gate.notified().await;
                    }
                    *self.staged.lock().unwrap() += 1;
                    Some(Reply::Image(ImageAttachment {
                        name,
                        media_type: a206_core::ImageType::sniff(&data)?,
                        digest: "image-digest".into(),
                        size: data.len() as u64,
                    }))
                }
                Command::ResolveApproval {
                    approval,
                    digest,
                    decision,
                    ..
                } => {
                    self.decisions
                        .lock()
                        .unwrap()
                        .push((approval, digest, decision));
                    self.decided.notify_one();
                    Some(Reply::Ok)
                }
                Command::CancelRunOf { message, .. } => {
                    // As the gateway does: only the run that message started.
                    if *self.origin.lock().unwrap() == Some(message) {
                        *self.cancels.lock().unwrap() += 1;
                        Some(Reply::Ok)
                    } else {
                        None
                    }
                }
                Command::Send {
                    thread,
                    text,
                    attachments,
                    images,
                } => {
                    self.sent.lock().unwrap().push(Command::Send {
                        thread,
                        text: text.clone(),
                        attachments,
                        images,
                    });
                    Some(self.reply(text).await)
                }
                _ => None,
            }
        }
    }

    /// Drive the scripted conversation from an editor that answers its
    /// permission request with `option`; returns what the editor was shown.
    async fn drive(gateway: Scripted, option: &'static str) -> (StopReason, Vec<SessionUpdate>) {
        let (agent, editor) = agent_client_protocol::Channel::duplex();
        let thread = gateway.id();
        tokio::spawn(serve_on(gateway, thread, agent));
        let shown = Arc::new(Mutex::new(Vec::new()));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(Mutex::new(None));
        let (record, ask, done) = (shown.clone(), asked.clone(), stop.clone());
        agent_client_protocol::Client
            .builder()
            .on_receive_notification(
                async move |notification: SessionNotification, _connection| {
                    record.lock().unwrap().push(notification.update);
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .on_receive_request(
                async move |request: RequestPermissionRequest, responder, _connection| {
                    ask.lock().unwrap().push(request.tool_call);
                    responder.respond(RequestPermissionResponse::new(
                        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option)),
                    ))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_with(editor, async move |connection| {
                let initialized = connection
                    .send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await?;
                assert!(initialized.agent_capabilities.prompt_capabilities.image);
                let session = connection
                    .send_request(NewSessionRequest::new("/"))
                    .block_task()
                    .await?;
                let response = connection
                    .send_request(PromptRequest::new(
                        session.session_id,
                        vec![
                            ContentBlock::from("List the files"),
                            ContentBlock::Image(ImageContent::new(png(), "image/png")),
                            ContentBlock::Resource(EmbeddedResource::new(
                                EmbeddedResourceResource::TextResourceContents(
                                    TextResourceContents::new("fn main() {}", "file:///main.rs"),
                                ),
                            )),
                        ],
                    ))
                    .block_task()
                    .await?;
                *done.lock().unwrap() = Some(response.stop_reason);
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(asked.lock().unwrap().len(), 1);
        let stop = stop.lock().unwrap().take().unwrap();
        let shown = shown.lock().unwrap().drain(..).collect();
        (stop, shown)
    }

    fn text(updates: &[SessionUpdate], thought: bool) -> String {
        updates
            .iter()
            .filter_map(|update| match (update, thought) {
                (SessionUpdate::AgentMessageChunk(chunk), false)
                | (SessionUpdate::AgentThoughtChunk(chunk), true) => match &chunk.content {
                    ContentBlock::Text(text) => Some(text.text.clone()),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn an_editor_sees_the_reply_stream_and_decides_its_approvals() {
        let gateway = Scripted::new();
        let (stop, shown) = drive(gateway.clone(), "allow").await;
        assert_eq!(stop, StopReason::EndTurn);
        // Only this prompt's reply, as it grew, never the earlier one.
        assert_eq!(text(&shown, false), "Hello world");
        assert!(
            shown
                .iter()
                .filter(|u| matches!(u, SessionUpdate::AgentMessageChunk(_)))
                .count()
                > 1,
            "the reply streamed in pieces"
        );
        assert_eq!(text(&shown, true), "Looking around");
        let started = shown
            .iter()
            .find_map(|u| match u {
                SessionUpdate::ToolCall(call) => Some(call),
                _ => None,
            })
            .unwrap();
        // Named per message, as providers may reuse call IDs across rounds.
        assert!(started.tool_call_id.0.ends_with("/call-1"));
        assert_eq!(started.kind, ToolKind::Execute);
        assert_eq!(started.status, ToolCallStatus::Pending);
        let finished = shown
            .iter()
            .find_map(|u| match u {
                SessionUpdate::ToolCallUpdate(update) => Some(update),
                _ => None,
            })
            .unwrap();
        assert_eq!(finished.fields.status, Some(ToolCallStatus::Completed));
        // The decision went back bound to the call's digest.
        let decisions = gateway.decisions.lock().unwrap().clone();
        assert_eq!(decisions.len(), 1);
        assert_eq!(decisions[0].1, "digest-call-1");
        assert_eq!(decisions[0].2, ApprovalDecision::Approve);
        // The prompt arrived as one message with its image and resource.
        let sent = gateway.sent.lock().unwrap();
        let Command::Send {
            text,
            attachments,
            images,
            ..
        } = &sent[0]
        else {
            panic!("expected a send");
        };
        assert_eq!(text, "List the files");
        assert_eq!(attachments[0].name, "main.rs");
        assert_eq!(attachments[0].text, "fn main() {}");
        assert_eq!(images.len(), 1);
    }

    #[tokio::test]
    async fn a_refused_permission_denies_the_call() {
        let gateway = Scripted::new();
        let (stop, shown) = drive(gateway.clone(), "deny").await;
        assert_eq!(stop, StopReason::EndTurn);
        assert_eq!(
            gateway.decisions.lock().unwrap()[0].2,
            ApprovalDecision::Deny
        );
        assert!(shown.iter().any(|u| matches!(
            u,
            SessionUpdate::ToolCallUpdate(update) if update.fields.status == Some(ToolCallStatus::Failed)
        )));
    }

    /// The smallest PNG signature is enough for the gateway's sniffing.
    fn png() -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")
    }

    #[tokio::test]
    async fn a_prompt_cancelled_while_it_is_prepared_is_never_sent() {
        let gate = Arc::new(tokio::sync::Notify::new());
        let gateway = Scripted {
            staging: Some(gate.clone()),
            ..Scripted::new()
        };
        // A run the app started is going meanwhile; it must not be stopped.
        gateway.change(|thread| {
            thread.messages.push(Message::new(
                Role::User,
                "from the app".into(),
                1,
                CodingBackend::Native,
            ));
            thread.state = RunState::Running;
        });
        let (agent, editor) = agent_client_protocol::Channel::duplex();
        tokio::spawn(serve_on(gateway.clone(), gateway.id(), agent));
        let staged = gateway.staged.clone();
        let stop = agent_client_protocol::Client
            .builder()
            .connect_with(editor, async move |connection| {
                connection
                    .send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await?;
                let session = connection
                    .send_request(NewSessionRequest::new("/"))
                    .block_task()
                    .await?
                    .session_id;
                let reply = connection.send_request(PromptRequest::new(
                    session.clone(),
                    vec![
                        ContentBlock::from("Describe this"),
                        ContentBlock::Image(ImageContent::new(png(), "image/png")),
                    ],
                ));
                // Cancel while the image is still being staged.
                tokio::time::sleep(POLL).await;
                connection.send_notification(CancelNotification::new(session))?;
                tokio::time::sleep(POLL).await;
                gate.notify_one();
                Ok(reply.block_task().await?.stop_reason)
            })
            .await
            .unwrap();
        assert_eq!(stop, StopReason::Cancelled);
        assert_eq!(*staged.lock().unwrap(), 1);
        assert!(gateway.sent.lock().unwrap().is_empty());
        assert_eq!(*gateway.cancels.lock().unwrap(), 0);
    }

    #[tokio::test]
    async fn cancelling_stops_the_prompts_own_run() {
        let gateway = Scripted {
            until_cancelled: true,
            ..Scripted::new()
        };
        let (agent, editor) = agent_client_protocol::Channel::duplex();
        tokio::spawn(serve_on(gateway.clone(), gateway.id(), agent));
        let stop = agent_client_protocol::Client
            .builder()
            .connect_with(editor, async move |connection| {
                connection
                    .send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await?;
                let session = connection
                    .send_request(NewSessionRequest::new("/"))
                    .block_task()
                    .await?
                    .session_id;
                let reply = connection.send_request(PromptRequest::new(
                    session.clone(),
                    vec![ContentBlock::from("Take your time")],
                ));
                tokio::time::sleep(POLL * 2).await;
                connection.send_notification(CancelNotification::new(session))?;
                Ok(reply.block_task().await?.stop_reason)
            })
            .await
            .unwrap();
        assert_eq!(stop, StopReason::Cancelled);
        assert_eq!(*gateway.cancels.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn a_late_cancel_leaves_a_run_the_app_started() {
        let gateway = Scripted {
            app_after: true,
            ..Scripted::new()
        };
        let (agent, editor) = agent_client_protocol::Channel::duplex();
        tokio::spawn(serve_on(gateway.clone(), gateway.id(), agent));
        agent_client_protocol::Client
            .builder()
            .connect_with(editor, async move |connection| {
                connection
                    .send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await?;
                let session = connection
                    .send_request(NewSessionRequest::new("/"))
                    .block_task()
                    .await?
                    .session_id;
                let reply = connection.send_request(PromptRequest::new(
                    session.clone(),
                    vec![ContentBlock::from("Quick one")],
                ));
                // Our run has ended and the app's is going.
                tokio::time::sleep(POLL * 2).await;
                connection.send_notification(CancelNotification::new(session))?;
                reply.block_task().await?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(*gateway.cancels.lock().unwrap(), 0);
    }

    #[tokio::test]
    async fn oversized_images_are_refused_before_the_gateway() {
        use base64::Engine as _;
        let gateway = Scripted::new();
        let huge =
            base64::engine::general_purpose::STANDARD
                .encode(vec![0u8; a206_core::MAX_IMAGE_BYTES + 1]);
        let refused = message(
            &gateway,
            vec![ContentBlock::Image(ImageContent::new(huge, "image/png"))],
        )
        .await
        .unwrap_err();
        assert_eq!(refused.code, ErrorCode::InvalidParams);
        assert_eq!(*gateway.staged.lock().unwrap(), 0);
    }

    #[test]
    fn attachments_are_named_by_their_file() {
        let deep = format!("file:///{}/main%20file.rs?x=1#L3", "deep/".repeat(60));
        assert!(deep.len() > MAX_NAME);
        assert_eq!(name(&deep, "attachment", 1), "main%20file.rs");
        assert_eq!(name("file:///", "attachment", 1), "attachment");
        assert_eq!(name("untitled:", "attachment", 1), "attachment");
        assert!(name(&format!("file:///{}", "é".repeat(300)), "x", 1).len() <= MAX_NAME);
        // Files that share a name keep the directories that tell them apart.
        assert_eq!(
            names(
                [
                    "file:///repo/client/Cargo.toml",
                    "file:///repo/server/Cargo.toml",
                    "file:///repo/README.md",
                ]
                .into_iter()
            ),
            ["client/Cargo.toml", "server/Cargo.toml", "README.md"]
        );
        // The same file twice stays as it is.
        assert_eq!(
            names(["file:///a/x.rs", "file:///a/x.rs"].into_iter()),
            ["a/x.rs", "a/x.rs"]
        );
    }

    #[test]
    fn rewritten_text_is_left_as_shown() {
        let mut sent = String::from("Hello");
        assert_eq!(
            appended(&mut sent, "Hello there").as_deref(),
            Some(" there")
        );
        assert_eq!(appended(&mut sent, "Goodbye"), None);
        assert_eq!(sent, "Hello there");
    }
}
