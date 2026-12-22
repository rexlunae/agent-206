//! Multi-session ACP v1 state, lifecycle, configuration, streaming mirror,
//! approval and elicitation forwarding.
use super::Gateway;
use super::protocol::{
    CONFIG_MODE, CONFIG_MODEL, CONFIG_THOUGHT_LEVEL, EFFORT_AUTO, ProtocolError,
    SetSessionModelRequest, SetSessionModelResponse, SlashAction, advertised_efforts, arguments,
    available_commands, call_id, config_options, elicitation_for_prompt, format_timestamp, kind,
    list_sessions_page, mode_id, output, parse_elicitation_answer, parse_mode,
    parse_permission_prompt_answer, parse_slash_command, permission_for_prompt, prepare_message,
    render_fork_history, replay_updates, resolve_catalog_model, session_mode_state, status,
    thread_updated_at,
};
use a206_core::{
    ApprovalDecision, ApprovalRequest, Command, EventKind, Id, Ignore, Message, Mode, Reply, Role,
    RunState, Snapshot, TextAttachment, Thread, ToolCallState, UserPrompt,
};
use agent_client_protocol::schema::v1::*;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

/// How often a running prompt polls the gateway event journal.
pub const POLL: Duration = Duration::from_millis(150);

pub type Connection = agent_client_protocol::ConnectionTo<agent_client_protocol::Client>;

/// Frozen source-conversation transcript retained on a forked ACP session
/// until the first prompt attaches it to the branched gateway conversation.
///
/// This preserves append-only source history using standard `Command::CreateThread`
/// and `Command::Send` without mutating the source conversation or requiring a
/// dedicated gateway fork opcode.
#[derive(Debug)]
struct ForkContext {
    source_thread: Id,
    history: Vec<Message>,
    injected: AtomicBool,
}

impl ForkContext {
    fn new(source_thread: Id, history: Vec<Message>) -> Self {
        let injected = history.is_empty();
        Self {
            source_thread,
            history,
            injected: AtomicBool::new(injected),
        }
    }

    fn take_attachment(&self) -> Option<TextAttachment> {
        if self.injected.swap(true, Ordering::SeqCst) {
            return None;
        }
        Some(TextAttachment::new(
            "forked-history.md".to_owned(),
            render_fork_history(self.source_thread, &self.history),
        ))
    }

    fn uninjected_history(&self) -> Option<&[Message]> {
        (!self.injected.load(Ordering::SeqCst)).then_some(self.history.as_slice())
    }
}

/// Per-session ACP handle attached to one gateway conversation.
#[derive(Debug)]
pub struct SessionHandle {
    pub thread: Id,
    pub session_id: SessionId,
    /// Set when the client cancels or closes this session while a prompt is in flight.
    cancelled: AtomicBool,
    /// The user message ID that started this session's current prompt run, if known.
    active_origin: Mutex<Option<Id>>,
    /// Frozen source history when this session was created via `session/fork`.
    fork: Option<ForkContext>,
}

impl SessionHandle {
    fn new(thread: Id, fork: Option<ForkContext>) -> Self {
        Self {
            thread,
            session_id: SessionId::new(thread.to_string()),
            cancelled: AtomicBool::new(false),
            active_origin: Mutex::new(None),
            fork,
        }
    }

    fn set_origin(&self, origin: Option<Id>) {
        if let Ok(mut guard) = self.active_origin.lock() {
            *guard = origin;
        }
    }

    fn current_origin(&self) -> Option<Id> {
        self.active_origin.lock().ok().and_then(|guard| *guard)
    }
}

/// Shared state across one ACP stdio/transport connection.
pub struct ServerState<G: Gateway> {
    pub gateway: G,
    /// When `Some`, confines this connection strictly to one existing thread (`INT-017`).
    pub pinned: Option<Id>,
    client_capabilities: Mutex<ClientCapabilities>,
    sessions: Mutex<HashMap<SessionId, Arc<SessionHandle>>>,
    /// Sessions explicitly closed via `session/close` until reloaded or resumed.
    closed: Mutex<HashSet<SessionId>>,
}

impl<G: Gateway> ServerState<G> {
    pub fn new(gateway: G, pinned: Option<Id>) -> Self {
        Self {
            gateway,
            pinned,
            client_capabilities: Mutex::new(ClientCapabilities::default()),
            sessions: Mutex::new(HashMap::new()),
            closed: Mutex::new(HashSet::new()),
        }
    }

    pub fn record_client_capabilities(&self, caps: ClientCapabilities) {
        if let Ok(mut guard) = self.client_capabilities.lock() {
            *guard = caps;
        }
    }

    pub fn client_supports_form_elicitation(&self) -> bool {
        self.client_capabilities.lock().ok().is_some_and(|caps| {
            caps.elicitation
                .as_ref()
                .is_some_and(ElicitationCapabilities::supports_form)
        })
    }

    fn attach(&self, thread: Id, fork: Option<ForkContext>) -> Arc<SessionHandle> {
        let session_id = SessionId::new(thread.to_string());
        if let Ok(mut closed) = self.closed.lock() {
            closed.remove(&session_id);
        }
        if let Ok(mut sessions) = self.sessions.lock() {
            if fork.is_none()
                && let Some(existing) = sessions.get(&session_id)
            {
                existing.cancelled.store(false, Ordering::SeqCst);
                return Arc::clone(existing);
            }
            let handle = Arc::new(SessionHandle::new(thread, fork));
            sessions.insert(session_id, Arc::clone(&handle));
            return handle;
        }
        Arc::new(SessionHandle::new(thread, fork))
    }

    fn detach(&self, session_id: &SessionId) -> Option<Arc<SessionHandle>> {
        let removed = self
            .sessions
            .lock()
            .ok()
            .and_then(|mut sessions| sessions.remove(session_id));
        if removed.is_some()
            && let Ok(mut closed) = self.closed.lock()
        {
            closed.insert(session_id.clone());
        }
        removed
    }

    fn resolve_attached(
        &self,
        session_id: &SessionId,
    ) -> Result<Arc<SessionHandle>, ProtocolError> {
        let thread_id = self.parse_and_check_session_id(session_id)?;
        if self
            .closed
            .lock()
            .ok()
            .is_some_and(|closed| closed.contains(session_id))
        {
            return Err(ProtocolError::SessionClosed);
        }
        if let Ok(sessions) = self.sessions.lock()
            && let Some(handle) = sessions.get(session_id)
        {
            return Ok(Arc::clone(handle));
        }
        // In single-thread pinned mode, allow direct use of the pinned ID
        // even before an explicit load/resume, provided it was not closed.
        if self.pinned == Some(thread_id) {
            return Ok(self.attach(thread_id, None));
        }
        Err(ProtocolError::SessionNotFound)
    }

    fn parse_and_check_session_id(&self, session_id: &SessionId) -> Result<Id, ProtocolError> {
        let thread_id =
            Id::parse_str(session_id.0.as_ref()).map_err(|_| ProtocolError::InvalidSessionId)?;
        if let Some(pinned) = self.pinned
            && pinned != thread_id
        {
            return Err(ProtocolError::PinnedSessionMismatch);
        }
        Ok(thread_id)
    }

    async fn snapshot(&self) -> Result<Snapshot, ProtocolError> {
        match self.gateway.call(Command::Snapshot).await {
            Some(Reply::Snapshot(snapshot)) => Ok(*snapshot),
            Some(Reply::Error(report)) => Err(ProtocolError::Gateway { report }),
            _ => Err(ProtocolError::GatewayUnavailable),
        }
    }

    /// `session/list`
    pub async fn list_sessions(
        &self,
        request: ListSessionsRequest,
    ) -> Result<ListSessionsResponse, ProtocolError> {
        let snapshot = self.snapshot().await?;
        list_sessions_page(&snapshot, self.pinned, &request)
    }

    /// `session/new`
    pub async fn new_session(
        &self,
        request: NewSessionRequest,
    ) -> Result<(NewSessionResponse, SessionId), ProtocolError> {
        if !request.mcp_servers.is_empty() {
            return Err(ProtocolError::McpServersDisallowed);
        }
        let now = crate::provider::now();
        if let Some(pinned) = self.pinned {
            let snapshot = self.snapshot().await?;
            let thread = snapshot
                .thread(pinned)
                .ok_or(ProtocolError::SessionNotFound)?;
            let handle = self.attach(pinned, None);
            let response = NewSessionResponse::new(handle.session_id.clone())
                .modes(session_mode_state(thread))
                .config_options(config_options(&snapshot, thread, now));
            return Ok((response, handle.session_id.clone()));
        }

        let title = request
            .meta
            .as_ref()
            .and_then(|meta| meta.get("title"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                request
                    .cwd
                    .file_name()
                    .and_then(|name| name.to_str())
                    .filter(|s| !s.is_empty())
                    .map(|name| format!("ACP · {name}"))
            })
            .unwrap_or_else(|| "ACP session".to_owned());
        let mode = match request
            .meta
            .as_ref()
            .and_then(|meta| meta.get("mode"))
            .and_then(|v| v.as_str())
        {
            Some(raw) => parse_mode(raw)?,
            None => Mode::Chat,
        };

        let created = match self
            .gateway
            .call(Command::CreateThread { title, mode })
            .await
        {
            Some(Reply::Thread(thread)) => *thread,
            Some(Reply::Error(report)) => return Err(ProtocolError::Gateway { report }),
            _ => return Err(ProtocolError::GatewayUnavailable),
        };
        let snapshot = self.snapshot().await?;
        let thread = snapshot.thread(created.id).unwrap_or(&created);
        let handle = self.attach(thread.id, None);
        let response = NewSessionResponse::new(handle.session_id.clone())
            .modes(session_mode_state(thread))
            .config_options(config_options(&snapshot, thread, now));
        Ok((response, handle.session_id.clone()))
    }

    /// `session/load`: attach an existing gateway conversation and replay its transcript.
    pub async fn load_session(
        &self,
        request: LoadSessionRequest,
        connection: &Connection,
    ) -> Result<LoadSessionResponse, ProtocolError> {
        if !request.mcp_servers.is_empty() {
            return Err(ProtocolError::McpServersDisallowed);
        }
        let thread_id = self.parse_and_check_session_id(&request.session_id)?;
        let snapshot = self.snapshot().await?;
        let thread = snapshot
            .thread(thread_id)
            .ok_or(ProtocolError::SessionNotFound)?;
        let handle = self.attach(thread_id, None);

        // Replay frozen fork history first if this was a forked session not yet prompted.
        if let Some(fork) = &handle.fork
            && let Some(source_history) = fork.uninjected_history()
        {
            for update in replay_updates(source_history) {
                notify(connection, &handle.session_id, update)
                    .map_err(|_| ProtocolError::GatewayUnavailable)?;
            }
        }
        for update in replay_updates(&thread.messages) {
            notify(connection, &handle.session_id, update)
                .map_err(|_| ProtocolError::GatewayUnavailable)?;
        }
        send_session_metadata(connection, &handle.session_id, thread);

        let now = crate::provider::now();
        Ok(LoadSessionResponse::new()
            .modes(session_mode_state(thread))
            .config_options(config_options(&snapshot, thread, now)))
    }

    /// `session/resume`: attach an existing gateway conversation without replaying history.
    pub async fn resume_session(
        &self,
        request: ResumeSessionRequest,
    ) -> Result<(ResumeSessionResponse, SessionId), ProtocolError> {
        if !request.mcp_servers.is_empty() {
            return Err(ProtocolError::McpServersDisallowed);
        }
        let thread_id = self.parse_and_check_session_id(&request.session_id)?;
        let snapshot = self.snapshot().await?;
        let thread = snapshot
            .thread(thread_id)
            .ok_or(ProtocolError::SessionNotFound)?;
        let handle = self.attach(thread_id, None);
        let now = crate::provider::now();
        let response = ResumeSessionResponse::new()
            .modes(session_mode_state(thread))
            .config_options(config_options(&snapshot, thread, now));
        Ok((response, handle.session_id.clone()))
    }

    /// `session/fork`: create a branched conversation preserving the source's
    /// append-only history without mutating the source thread.
    pub async fn fork_session(
        &self,
        request: ForkSessionRequest,
    ) -> Result<(ForkSessionResponse, SessionId), ProtocolError> {
        if !request.mcp_servers.is_empty() {
            return Err(ProtocolError::McpServersDisallowed);
        }
        if self.pinned.is_some() {
            return Err(ProtocolError::ForkDisabledWhenPinned);
        }
        let source_id = self.parse_and_check_session_id(&request.session_id)?;
        let snapshot = self.snapshot().await?;
        let source = snapshot
            .thread(source_id)
            .ok_or(ProtocolError::SessionNotFound)?;
        let source_history = source.messages.clone();
        let source_model = source.model.clone();
        let source_effort = source.effort.clone();
        let fork_mode = if source.mode.agent_only() {
            Mode::Chat
        } else {
            source.mode
        };
        let mut fork_title = format!("{} (fork)", source.title);
        if fork_title.len() > 512 {
            let mut end = 505;
            while !fork_title.is_char_boundary(end) {
                end -= 1;
            }
            fork_title.truncate(end);
            fork_title.push_str(" (fork)");
        }

        let created = match self
            .gateway
            .call(Command::CreateThread {
                title: fork_title,
                mode: fork_mode,
            })
            .await
        {
            Some(Reply::Thread(thread)) => *thread,
            Some(Reply::Error(report)) => return Err(ProtocolError::Gateway { report }),
            _ => return Err(ProtocolError::GatewayUnavailable),
        };

        let now = crate::provider::now();
        // Preserve the source conversation's model if still valid in a live catalog.
        if let Some(model) = source_model
            && snapshot
                .catalogs
                .iter()
                .any(|c| !c.stale(now) && c.models.iter().any(|m| m.key == model))
            && let Some(Reply::Thread(_)) = self
                .gateway
                .call(Command::ConfigureThread {
                    id: created.id,
                    mode: fork_mode,
                    model: Some(model.clone()),
                    subagent_models: BTreeSet::new(),
                })
                .await
            && let Some(effort) = source_effort
            && advertised_efforts(&snapshot, Some(&model), now)
                .iter()
                .any(|allowed| allowed == &effort)
        {
            self.gateway
                .call(Command::SetEffort {
                    thread: created.id,
                    effort: Some(effort),
                })
                .await;
        }

        let updated_snapshot = self.snapshot().await?;
        let thread = updated_snapshot.thread(created.id).unwrap_or(&created);
        let preserved = source_history.len();
        let handle = self.attach(thread.id, Some(ForkContext::new(source_id, source_history)));

        let mut meta = Meta::new();
        meta.insert(
            "forkedFrom".into(),
            serde_json::json!(source_id.to_string()),
        );
        meta.insert("preservedMessages".into(), serde_json::json!(preserved));

        let response = ForkSessionResponse::new(handle.session_id.clone())
            .modes(session_mode_state(thread))
            .config_options(config_options(&updated_snapshot, thread, now))
            .meta(meta);
        Ok((response, handle.session_id.clone()))
    }

    /// `session/close`: cancel any prompt run started by this handle and detach it.
    pub async fn close_session(
        &self,
        request: CloseSessionRequest,
    ) -> Result<CloseSessionResponse, ProtocolError> {
        let _ = self.parse_and_check_session_id(&request.session_id)?;
        let handle = self
            .detach(&request.session_id)
            .ok_or(ProtocolError::SessionNotFound)?;
        handle.cancelled.store(true, Ordering::SeqCst);
        if let Some(origin) = handle.current_origin() {
            self.gateway
                .call(Command::CancelRunOf {
                    thread: handle.thread,
                    message: origin,
                })
                .await;
        }
        Ok(CloseSessionResponse::new())
    }

    /// `session/set_mode`
    pub async fn set_mode(
        &self,
        request: SetSessionModeRequest,
        connection: &Connection,
    ) -> Result<SetSessionModeResponse, ProtocolError> {
        let handle = self.resolve_attached(&request.session_id)?;
        let new_mode = parse_mode(request.mode_id.0.as_ref())?;
        self.apply_mode(&handle, new_mode, connection).await?;
        Ok(SetSessionModeResponse::new())
    }

    /// `session/set_model`
    pub async fn set_model(
        &self,
        request: SetSessionModelRequest,
        connection: &Connection,
    ) -> Result<SetSessionModelResponse, ProtocolError> {
        let handle = self.resolve_attached(&request.session_id)?;
        self.apply_model(&handle, &request.model_id, connection)
            .await?;
        Ok(SetSessionModelResponse::new())
    }

    /// `session/set_config_option`
    pub async fn set_config_option(
        &self,
        request: SetSessionConfigOptionRequest,
        connection: &Connection,
    ) -> Result<SetSessionConfigOptionResponse, ProtocolError> {
        let handle = self.resolve_attached(&request.session_id)?;
        let config_id = request.config_id.0.as_ref();
        let value = request
            .value
            .as_value_id()
            .ok_or_else(|| ProtocolError::ExpectedStringConfigValue {
                id: config_id.to_owned(),
            })?
            .0
            .as_ref();
        let options = match config_id {
            CONFIG_MODE => {
                let mode = parse_mode(value)?;
                self.apply_mode(&handle, mode, connection).await?
            }
            CONFIG_MODEL => self.apply_model(&handle, value, connection).await?,
            CONFIG_THOUGHT_LEVEL => {
                let effort = if value.is_empty() || value.eq_ignore_ascii_case(EFFORT_AUTO) {
                    None
                } else {
                    Some(value.to_owned())
                };
                self.apply_effort(&handle, effort, connection).await?
            }
            other => {
                return Err(ProtocolError::UnknownConfigOption {
                    id: other.to_owned(),
                });
            }
        };
        Ok(SetSessionConfigOptionResponse::new(options))
    }

    async fn apply_mode(
        &self,
        handle: &SessionHandle,
        new_mode: Mode,
        connection: &Connection,
    ) -> Result<Vec<SessionConfigOption>, ProtocolError> {
        let snapshot = self.snapshot().await?;
        let thread = snapshot
            .thread(handle.thread)
            .ok_or(ProtocolError::SessionNotFound)?;
        let updated = match self
            .gateway
            .call(Command::ConfigureThread {
                id: thread.id,
                mode: new_mode,
                model: thread.model.clone(),
                subagent_models: thread.subagent_models.clone(),
            })
            .await
        {
            Some(Reply::Thread(updated)) => *updated,
            Some(Reply::Error(report)) => return Err(ProtocolError::Gateway { report }),
            _ => return Err(ProtocolError::GatewayUnavailable),
        };
        let refreshed = self.snapshot().await.unwrap_or(snapshot);
        let options = config_options(&refreshed, &updated, crate::provider::now());
        notify(
            connection,
            &handle.session_id,
            SessionUpdate::CurrentModeUpdate(CurrentModeUpdate::new(mode_id(updated.mode))),
        )
        .ignore();
        notify(
            connection,
            &handle.session_id,
            SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(options.clone())),
        )
        .ignore();
        Ok(options)
    }

    async fn apply_model(
        &self,
        handle: &SessionHandle,
        raw_model: &str,
        connection: &Connection,
    ) -> Result<Vec<SessionConfigOption>, ProtocolError> {
        let snapshot = self.snapshot().await?;
        let thread = snapshot
            .thread(handle.thread)
            .ok_or(ProtocolError::SessionNotFound)?;
        let now = crate::provider::now();
        let resolved = resolve_catalog_model(&snapshot, raw_model, now)?;
        let updated = match self
            .gateway
            .call(Command::ConfigureThread {
                id: thread.id,
                mode: thread.mode,
                model: Some(resolved),
                subagent_models: thread.subagent_models.clone(),
            })
            .await
        {
            Some(Reply::Thread(updated)) => *updated,
            Some(Reply::Error(report)) => return Err(ProtocolError::Gateway { report }),
            _ => return Err(ProtocolError::GatewayUnavailable),
        };
        let refreshed = self.snapshot().await.unwrap_or(snapshot);
        let options = config_options(&refreshed, &updated, crate::provider::now());
        notify(
            connection,
            &handle.session_id,
            SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(options.clone())),
        )
        .ignore();
        Ok(options)
    }

    async fn apply_effort(
        &self,
        handle: &SessionHandle,
        effort: Option<String>,
        connection: &Connection,
    ) -> Result<Vec<SessionConfigOption>, ProtocolError> {
        let snapshot = self.snapshot().await?;
        let thread = snapshot
            .thread(handle.thread)
            .ok_or(ProtocolError::SessionNotFound)?;
        let now = crate::provider::now();
        if let Some(level) = effort.as_deref() {
            if thread.model.is_none() {
                return Err(ProtocolError::NoModelForEffort);
            }
            let advertised = advertised_efforts(&snapshot, thread.model.as_ref(), now);
            if !advertised.iter().any(|allowed| allowed == level) {
                return Err(ProtocolError::UnsupportedEffort {
                    effort: level.to_owned(),
                });
            }
        }
        match self
            .gateway
            .call(Command::SetEffort {
                thread: handle.thread,
                effort,
            })
            .await
        {
            Some(Reply::Ok) => {}
            Some(Reply::Error(report)) => return Err(ProtocolError::Gateway { report }),
            _ => return Err(ProtocolError::GatewayUnavailable),
        }
        let refreshed = self.snapshot().await?;
        let updated = refreshed
            .thread(handle.thread)
            .ok_or(ProtocolError::SessionNotFound)?;
        let options = config_options(&refreshed, updated, crate::provider::now());
        notify(
            connection,
            &handle.session_id,
            SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(options.clone())),
        )
        .ignore();
        Ok(options)
    }

    /// `session/cancel`
    pub fn cancel_session(&self, session_id: &SessionId) {
        if let Ok(sessions) = self.sessions.lock()
            && let Some(handle) = sessions.get(session_id)
        {
            handle.cancelled.store(true, Ordering::SeqCst);
        }
    }

    /// `session/prompt`
    pub async fn run_prompt(
        &self,
        request: PromptRequest,
        connection: &Connection,
    ) -> Result<StopReason, Error> {
        let handle = self
            .resolve_attached(&request.session_id)
            .map_err(ProtocolError::into_rpc)?;
        handle.cancelled.store(false, Ordering::SeqCst);
        handle.set_origin(None);

        // Handle slash commands directly through standard gateway commands.
        if let Some(action) =
            parse_slash_command(&request.prompt).map_err(ProtocolError::into_rpc)?
        {
            return self
                .run_slash_command(&handle, action, connection)
                .await
                .map_err(ProtocolError::into_rpc);
        }

        let (text, mut attachments, images) = prepare_message(&self.gateway, request.prompt)
            .await
            .map_err(ProtocolError::into_rpc)?;
        if let Some(fork) = &handle.fork
            && let Some(history_attachment) = fork.take_attachment()
        {
            attachments.insert(0, history_attachment);
        }

        let (mut cursor, mut mirror) = match self.gateway.call(Command::Snapshot).await {
            Some(Reply::Snapshot(snapshot)) => {
                let thread = snapshot
                    .threads
                    .iter()
                    .find(|candidate| candidate.id == handle.thread)
                    .ok_or_else(|| {
                        Error::invalid_params().data("The conversation no longer exists")
                    })?;
                (snapshot.last_event, Mirror::after(thread, &text))
            }
            _ => return Err(Error::internal_error().data("Gateway unavailable")),
        };

        // Cancelled while preparing attachments/images: never send.
        if handle.cancelled.load(Ordering::SeqCst) {
            return Ok(StopReason::Cancelled);
        }

        let mut stopped = false;
        let thread = handle.thread;
        let sending = tokio::spawn({
            let gateway = self.gateway.clone();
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

        let supports_elicitation = self.client_supports_form_elicitation();
        let reply = loop {
            tokio::select! {
                reply = &mut sending => break reply.ok().flatten(),
                () = tokio::time::sleep(POLL) => {
                    if handle.cancelled.load(Ordering::SeqCst) && !stopped {
                        self.refresh(
                            &handle,
                            &mut mirror,
                            connection,
                            supports_elicitation,
                        )
                        .await?;
                        if let Some(message) = mirror.ours {
                            stopped = true;
                            self.gateway
                                .call(Command::CancelRunOf { thread, message })
                                .await;
                        }
                    }
                    let (changed, activity) =
                        match self.gateway.call(Command::Events { after: cursor }).await {
                            Some(Reply::Events(events)) => {
                                if let Some(last) = events.last() {
                                    cursor = last.sequence;
                                }
                                changes(&events, thread)
                            }
                            _ => (true, Vec::new()),
                        };
                    for title in activity {
                        notify(
                            connection,
                            &handle.session_id,
                            SessionUpdate::AgentThoughtChunk(ContentChunk::new(
                                format!("{title}\n").into(),
                            )),
                        )?;
                    }
                    if changed {
                        cursor = self
                            .refresh(&handle, &mut mirror, connection, supports_elicitation)
                            .await?
                            .unwrap_or(cursor);
                    }
                }
            }
        };

        self.refresh(&handle, &mut mirror, connection, supports_elicitation)
            .await?;
        handle.set_origin(None);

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
            Some(Reply::Error(error)) => Err(super::protocol::rpc_error_from_report(&error)),
            _ => Err(Error::internal_error()
                .data("Gateway could not complete this prompt; inspect the conversation")),
        }
    }

    async fn run_slash_command(
        &self,
        handle: &SessionHandle,
        action: SlashAction,
        connection: &Connection,
    ) -> Result<StopReason, ProtocolError> {
        let confirmation = match action {
            SlashAction::Compact => {
                match self
                    .gateway
                    .call(Command::CompactThread {
                        thread: handle.thread,
                    })
                    .await
                {
                    Some(Reply::Thread(_)) | Some(Reply::Ok) => {
                        "Conversation compacted.".to_owned()
                    }
                    Some(Reply::Error(report)) => return Err(ProtocolError::Gateway { report }),
                    _ => return Err(ProtocolError::GatewayUnavailable),
                }
            }
            SlashAction::Rename(title) => {
                match self
                    .gateway
                    .call(Command::RenameThread {
                        id: handle.thread,
                        title: title.clone(),
                    })
                    .await
                {
                    Some(Reply::Ok) => {
                        notify(
                            connection,
                            &handle.session_id,
                            SessionUpdate::SessionInfoUpdate(
                                SessionInfoUpdate::new().title(title.clone()),
                            ),
                        )
                        .ignore();
                        format!("Renamed conversation to \"{title}\".")
                    }
                    Some(Reply::Error(report)) => return Err(ProtocolError::Gateway { report }),
                    _ => return Err(ProtocolError::GatewayUnavailable),
                }
            }
            SlashAction::Mode(raw) => {
                let mode = parse_mode(&raw)?;
                self.apply_mode(handle, mode, connection).await?;
                format!("Switched mode to {}.", mode.label())
            }
            SlashAction::Model(raw) => {
                self.apply_model(handle, &raw, connection).await?;
                format!("Selected model {raw}.")
            }
            SlashAction::Effort(effort) => {
                let label = effort.clone().unwrap_or_else(|| EFFORT_AUTO.to_owned());
                self.apply_effort(handle, effort, connection).await?;
                format!("Set reasoning effort to {label}.")
            }
            SlashAction::Pause => {
                match self
                    .gateway
                    .call(Command::PauseRun {
                        thread: handle.thread,
                    })
                    .await
                {
                    Some(Reply::Ok) => "Paused active run.".to_owned(),
                    Some(Reply::Error(report)) => return Err(ProtocolError::Gateway { report }),
                    _ => return Err(ProtocolError::GatewayUnavailable),
                }
            }
            SlashAction::Resume => {
                match self
                    .gateway
                    .call(Command::ResumeRun {
                        thread: handle.thread,
                    })
                    .await
                {
                    Some(Reply::Ok) => "Resumed paused run.".to_owned(),
                    Some(Reply::Error(report)) => return Err(ProtocolError::Gateway { report }),
                    _ => return Err(ProtocolError::GatewayUnavailable),
                }
            }
            SlashAction::Stop => {
                match self
                    .gateway
                    .call(Command::CancelRun {
                        thread: handle.thread,
                    })
                    .await
                {
                    Some(Reply::Ok) => "Stopped active run.".to_owned(),
                    Some(Reply::Error(report)) => return Err(ProtocolError::Gateway { report }),
                    _ => return Err(ProtocolError::GatewayUnavailable),
                }
            }
        };
        notify(
            connection,
            &handle.session_id,
            SessionUpdate::AgentMessageChunk(ContentChunk::new(confirmation.into())),
        )
        .ignore();
        Ok(StopReason::EndTurn)
    }

    async fn refresh(
        &self,
        handle: &SessionHandle,
        mirror: &mut Mirror,
        connection: &Connection,
        supports_elicitation: bool,
    ) -> Result<Option<u64>, Error> {
        let Some(Reply::Snapshot(snapshot)) = self.gateway.call(Command::Snapshot).await else {
            return Ok(None);
        };
        let Some(current) = snapshot.threads.iter().find(|t| t.id == handle.thread) else {
            return Ok(Some(snapshot.last_event));
        };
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
            if mirror.ours.is_some() {
                handle.set_origin(mirror.ours);
            }
        }
        for update in mirror.update(current) {
            notify(connection, &handle.session_id, update)?;
        }
        for approval in mirror.new_approvals(current) {
            forward_approval(
                self.gateway.clone(),
                handle.thread,
                handle.session_id.clone(),
                approval,
                connection.clone(),
            )?;
        }
        for user_prompt in mirror.new_prompts(current) {
            forward_prompt(
                self.gateway.clone(),
                handle.thread,
                handle.session_id.clone(),
                user_prompt,
                supports_elicitation,
                connection.clone(),
            )?;
        }
        Ok(Some(snapshot.last_event))
    }
}

/// Emit `available_commands_update` for a newly attached session.
pub fn send_available_commands(connection: &Connection, session: &SessionId) {
    notify(
        connection,
        session,
        SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(available_commands())),
    )
    .ignore();
}

/// Emit title, timestamp and slash commands for a loaded session.
fn send_session_metadata(connection: &Connection, session: &SessionId, thread: &Thread) {
    let mut info = SessionInfoUpdate::new().title(thread.title.clone());
    if let Some(updated_at) = format_timestamp(thread_updated_at(thread)) {
        info = info.updated_at(updated_at);
    }
    notify(connection, session, SessionUpdate::SessionInfoUpdate(info)).ignore();
    send_available_commands(connection, session);
}

pub fn notify(
    connection: &Connection,
    session: &SessionId,
    update: SessionUpdate,
) -> Result<(), Error> {
    connection.send_notification(SessionNotification::new(session.clone(), update))
}

/// Whether `events` touch `thread`, and the backend activity titles they report.
pub fn changes(events: &[a206_core::Event], thread: Id) -> (bool, Vec<String>) {
    let mut changed = false;
    let mut activity = Vec::new();
    for event in events {
        match &event.kind {
            EventKind::ThreadChanged { id } if *id == thread => changed = true,
            EventKind::ApprovalRequested { thread: id, .. }
            | EventKind::ApprovalResolved { thread: id, .. }
            | EventKind::PromptRequested { thread: id, .. }
            | EventKind::PromptResolved { thread: id, .. }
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

/// Forward a pending gateway tool approval to the ACP client and return its
/// answer strictly bound to the single-use approval ID + argument digest.
fn forward_approval<G: Gateway>(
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
            // Refused, dismissed, cancelled or unanswerable: fail closed.
            _ => ApprovalDecision::Deny,
        };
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

/// Forward a pending `ask_user` [`UserPrompt`] to the ACP client via
/// `elicitation/create` (when the client advertised form elicitation) or via
/// `session/request_permission` fallback for choice-only prompts.
fn forward_prompt<G: Gateway>(
    gateway: G,
    thread: Id,
    session: SessionId,
    prompt: UserPrompt,
    supports_elicitation: bool,
    connection: Connection,
) -> Result<(), Error> {
    if !supports_elicitation && prompt.choices.is_empty() {
        // Free-text prompt when the client does not support form elicitation:
        // leave it open for the desktop/web client rather than declining it.
        return Ok(());
    }
    let asking = connection.clone();
    connection.spawn(async move {
        let answer = if supports_elicitation {
            let request = elicitation_for_prompt(session, &prompt);
            match asking.send_request(request).block_task().await {
                Ok(response) => parse_elicitation_answer(&prompt, response),
                Err(_) => a206_core::PromptAnswer::Decline,
            }
        } else {
            let request = permission_for_prompt(session, &prompt);
            match asking.send_request(request).block_task().await {
                Ok(response) => parse_permission_prompt_answer(&prompt, response),
                Err(_) => a206_core::PromptAnswer::Decline,
            }
        };
        gateway
            .call(Command::AnswerPrompt {
                thread,
                prompt: prompt.id,
                answer,
            })
            .await;
        Ok(())
    })
}

/// Incremental diff of one prompt's streaming reply against what was sent.
#[derive(Debug, Default)]
pub struct Mirror {
    /// Messages already in the conversation before this prompt began.
    pub earlier: BTreeSet<Id>,
    /// Per new assistant message: `(text, reasoning)` already emitted.
    sent: BTreeMap<Id, (String, String)>,
    /// Per tool call: last reported state.
    calls: BTreeMap<String, ToolCallState>,
    /// Approvals already forwarded to the client.
    asked: BTreeSet<Id>,
    /// `ask_user` prompts already forwarded to the client.
    prompted: BTreeSet<Id>,
    /// This prompt's text and the gateway user message ID once observed.
    pub text: String,
    pub ours: Option<Id>,
}

impl Mirror {
    /// Start mirroring strictly after `thread`'s existing messages, approvals
    /// and user prompts.
    pub fn after(thread: &Thread, text: &str) -> Self {
        Self {
            text: text.to_owned(),
            earlier: thread.messages.iter().map(|message| message.id).collect(),
            asked: thread
                .approvals
                .iter()
                .map(|approval| approval.id)
                .collect(),
            prompted: thread.prompts.iter().map(|prompt| prompt.id).collect(),
            ..Self::default()
        }
    }

    /// Compute incremental `SessionUpdate`s bringing the editor up to `thread`.
    pub fn update(&mut self, thread: &Thread) -> Vec<SessionUpdate> {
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
                let state = status(&call.state);
                let id = call_id(message.id, &call.id);
                match self.calls.insert(id.clone(), call.state) {
                    None => updates.push(SessionUpdate::ToolCall(
                        ToolCall::new(id, call.tool.clone())
                            .kind(kind(&call.tool))
                            .status(state)
                            .raw_input(arguments(&call.arguments))
                            .content(output(call)),
                    )),
                    Some(previous) if previous != call.state => {
                        updates.push(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                            id,
                            ToolCallUpdateFields::new()
                                .status(state)
                                .content(output(call)),
                        )))
                    }
                    Some(_) => {}
                }
            }
        }
        updates
    }

    /// Pending approvals not yet forwarded to the client.
    pub fn new_approvals(&mut self, thread: &Thread) -> Vec<ApprovalRequest> {
        thread
            .approvals
            .iter()
            .filter(|approval| self.asked.insert(approval.id))
            .cloned()
            .collect()
    }

    /// Pending `ask_user` prompts not yet forwarded to the client.
    pub fn new_prompts(&mut self, thread: &Thread) -> Vec<UserPrompt> {
        thread
            .prompts
            .iter()
            .filter(|prompt| self.prompted.insert(prompt.id))
            .cloned()
            .collect()
    }
}

/// Return what `now` appends to `sent`, recording it as sent.
pub fn appended(sent: &mut String, now: &str) -> Option<String> {
    let more = now.strip_prefix(sent.as_str())?;
    if more.is_empty() {
        return None;
    }
    let more = more.to_owned();
    sent.push_str(&more);
    Some(more)
}
