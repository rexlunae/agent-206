//! Multi-session ACP v1 state, lifecycle, configuration, streaming mirror,
//! approval and elicitation forwarding.
use super::Gateway;
use super::protocol::{
    CONFIG_MODE, CONFIG_MODEL, CONFIG_THOUGHT_LEVEL, EFFORT_AUTO, ProtocolError,
    SetSessionModelRequest, SetSessionModelResponse, SlashAction, advertised_efforts, arguments,
    available_commands, call_id, config_options, elicitation_for_prompt, format_timestamp, kind,
    list_sessions_page, mode_id, output, parse_acp_cwd, parse_elicitation_answer, parse_mode,
    parse_permission_prompt_answer, parse_slash_command, permission_for_prompt, prepare_message,
    replay_updates, resolve_catalog_model, session_mode_state, status, thread_updated_at,
};
use a206_core::{
    ApprovalDecision, ApprovalRequest, CodingBackend, Command, ErrorKind, EventKind, Id, Ignore,
    Mode, Reply, Role, RunState, Snapshot, Thread, ToolCallState, UserPrompt,
};
use agent_client_protocol::schema::v1::*;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// How often a running prompt polls the gateway event journal.
pub const POLL: Duration = Duration::from_millis(150);

/// Maximum concurrent long-lived gateway runs (`Command::Send` and
/// `Command::CompactThreadAs`) admitted on one ACP connection.
///
/// Kept strictly below [`crate::gateway::CONNECTION_CONCURRENCY`] so the
/// remaining transport slots stay free for polling, tool approvals,
/// `ask_user` answers and cancellation.
pub const MAX_CONCURRENT_PROMPTS: usize = crate::gateway::CONNECTION_CONCURRENCY / 2;

const _: () = assert!(
    MAX_CONCURRENT_PROMPTS > 0 && MAX_CONCURRENT_PROMPTS < crate::gateway::CONNECTION_CONCURRENCY
);

pub type Connection = agent_client_protocol::ConnectionTo<agent_client_protocol::Client>;

/// Per-session ACP handle attached to one gateway conversation.
#[derive(Debug)]
pub struct SessionHandle {
    pub thread: Id,
    pub session_id: SessionId,
    /// Active turn cancellation token, cancelled on `session/cancel` or `session/close`.
    cancel_token: Mutex<CancellationToken>,
    /// The operation/message ID that started this session's current prompt or
    /// compaction run, if known.
    active_origin: Mutex<Option<Id>>,
}

impl SessionHandle {
    fn new(thread: Id) -> Self {
        Self {
            thread,
            session_id: SessionId::new(thread.to_string()),
            cancel_token: Mutex::new(CancellationToken::new()),
            active_origin: Mutex::new(None),
        }
    }

    fn begin_turn(&self) -> CancellationToken {
        let fresh = CancellationToken::new();
        if let Ok(mut guard) = self.cancel_token.lock() {
            *guard = fresh.clone();
        }
        self.set_origin(None);
        fresh
    }

    fn trigger_cancel(&self) {
        if let Ok(guard) = self.cancel_token.lock() {
            guard.cancel();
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
    /// Bounds concurrent long-lived gateway runs below the gateway transport
    /// permit limit so control commands (answers, approvals, cancels, polls)
    /// can never deadlock behind occupied slots.
    run_permits: Arc<tokio::sync::Semaphore>,
}

impl<G: Gateway> ServerState<G> {
    pub fn new(gateway: G, pinned: Option<Id>) -> Self {
        Self {
            gateway,
            pinned,
            client_capabilities: Mutex::new(ClientCapabilities::default()),
            sessions: Mutex::new(HashMap::new()),
            closed: Mutex::new(HashSet::new()),
            run_permits: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_PROMPTS)),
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

    fn attach(&self, thread: Id) -> Arc<SessionHandle> {
        let session_id = SessionId::new(thread.to_string());
        if let Ok(mut closed) = self.closed.lock() {
            closed.remove(&session_id);
        }
        if let Ok(mut sessions) = self.sessions.lock() {
            if let Some(existing) = sessions.get(&session_id) {
                return Arc::clone(existing);
            }
            let handle = Arc::new(SessionHandle::new(thread));
            sessions.insert(session_id, Arc::clone(&handle));
            return handle;
        }
        Arc::new(SessionHandle::new(thread))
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
            return Ok(self.attach(thread_id));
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
            let handle = self.attach(pinned);
            let response = NewSessionResponse::new(handle.session_id.clone())
                .modes(session_mode_state(thread))
                .config_options(config_options(&snapshot, thread, now));
            return Ok((response, handle.session_id.clone()));
        }

        let cwd = parse_acp_cwd(&request.cwd)?;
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
        if let Some(cwd) = cwd {
            match self
                .gateway
                .call(Command::SetAcpCwd {
                    thread: created.id,
                    cwd: Some(cwd),
                })
                .await
            {
                Some(Reply::Ok) => {}
                Some(Reply::Error(report)) => return Err(ProtocolError::Gateway { report }),
                _ => return Err(ProtocolError::GatewayUnavailable),
            }
        }
        let snapshot = self.snapshot().await?;
        let thread = snapshot.thread(created.id).unwrap_or(&created);
        let handle = self.attach(thread.id);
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
        let handle = self.attach(thread_id);

        for update in replay_updates(&self.gateway, &thread.messages).await {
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
        let handle = self.attach(thread_id);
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
        let cwd = parse_acp_cwd(&request.cwd)?;
        let snapshot = self.snapshot().await?;
        let source = snapshot
            .thread(source_id)
            .ok_or(ProtocolError::SessionNotFound)?;
        let fork_mode = if source.agent.is_some() || source.works_as.is_some() {
            None
        } else if source.mode.agent_only() {
            Some(Mode::Chat)
        } else {
            None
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
            .call(Command::ForkThread {
                source: source_id,
                up_to_message: None,
                title: Some(fork_title),
                mode: fork_mode,
                cwd,
            })
            .await
        {
            Some(Reply::Thread(thread)) => *thread,
            Some(Reply::Error(report)) => return Err(ProtocolError::Gateway { report }),
            _ => return Err(ProtocolError::GatewayUnavailable),
        };

        let now = crate::provider::now();
        let updated_snapshot = self.snapshot().await?;
        let thread = updated_snapshot.thread(created.id).unwrap_or(&created);
        let preserved = thread.messages.len();
        let handle = self.attach(thread.id);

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

    /// `session/close`: cancel any prompt or compaction run started by this
    /// handle and detach it.
    pub async fn close_session(
        &self,
        request: CloseSessionRequest,
    ) -> Result<CloseSessionResponse, ProtocolError> {
        let _ = self.parse_and_check_session_id(&request.session_id)?;
        let handle = self
            .detach(&request.session_id)
            .ok_or(ProtocolError::SessionNotFound)?;
        handle.trigger_cancel();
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
        if thread.backend == CodingBackend::Acp {
            return Err(ProtocolError::ExternalBackendModelManaged);
        }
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
        if thread.backend == CodingBackend::Acp {
            return Err(ProtocolError::ExternalBackendModelManaged);
        }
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

    /// Advertise the slash commands the session's thread accepts, read from
    /// the thread's current backend. A thread that cannot be read is
    /// advertised the commands every backend accepts, never the ones an
    /// external backend refuses.
    pub async fn send_available_commands(&self, connection: &Connection, session: &SessionId) {
        let backend = match self.snapshot().await {
            Ok(snapshot) => self
                .parse_and_check_session_id(session)
                .ok()
                .and_then(|id| snapshot.thread(id).map(|thread| thread.backend)),
            Err(error) => {
                tracing::warn!(
                    error = &error as &dyn std::error::Error,
                    "reading the session's backend to advertise its commands failed"
                );
                None
            }
        };
        send_available_commands(connection, session, backend.unwrap_or(CodingBackend::Acp));
    }

    /// `session/cancel`
    pub fn cancel_session(&self, session_id: &SessionId) {
        if let Ok(sessions) = self.sessions.lock()
            && let Some(handle) = sessions.get(session_id)
        {
            handle.trigger_cancel();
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

        // Handle slash commands directly through standard gateway commands.
        // They never replace the session's cancellation token: a `/pause`
        // sent during a prompt must leave `session/cancel` reaching that
        // prompt. Only an admitted compaction registers a turn.
        if let Some(action) =
            parse_slash_command(&request.prompt).map_err(ProtocolError::into_rpc)?
        {
            return self
                .run_slash_command(&handle, action, connection)
                .await
                .map_err(ProtocolError::into_rpc);
        }

        let permit = self.run_permits.clone().try_acquire_owned().map_err(|_| {
            ProtocolError::TooManyConcurrentPrompts {
                limit: MAX_CONCURRENT_PROMPTS,
            }
            .into_rpc()
        })?;
        // Registered only once the prompt is admitted, so a refused prompt
        // never replaces the token of the run that is already going.
        let cancel_token = handle.begin_turn();

        let (text, attachments, images) = prepare_message(&self.gateway, request.prompt)
            .await
            .map_err(ProtocolError::into_rpc)?;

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
        if cancel_token.is_cancelled() {
            return Ok(StopReason::Cancelled);
        }

        let mut stopped = false;
        let thread = handle.thread;
        let sending = tokio::spawn({
            let gateway = self.gateway.clone();
            async move {
                let _permit = permit;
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
        let mut cancel_notified = false;
        let reply = loop {
            tokio::select! {
                reply = &mut sending => break reply.ok().flatten(),
                () = cancel_token.cancelled(), if !cancel_notified => {
                    cancel_notified = true;
                    if !stopped {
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
                }
                () = tokio::time::sleep(POLL) => {
                    if cancel_token.is_cancelled() && !stopped {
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
                let permit = self.run_permits.clone().try_acquire_owned().map_err(|_| {
                    ProtocolError::TooManyConcurrentPrompts {
                        limit: MAX_CONCURRENT_PROMPTS,
                    }
                })?;
                let cancel_token = handle.begin_turn();
                let thread = handle.thread;
                let operation = Id::new_v4();
                handle.set_origin(Some(operation));
                let compacting = tokio::spawn({
                    let gateway = self.gateway.clone();
                    async move {
                        let _permit = permit;
                        gateway
                            .call(Command::CompactThreadAs { thread, operation })
                            .await
                    }
                });
                tokio::pin!(compacting);

                let mut cancel_notified = false;
                let mut stopped = false;
                let reply = loop {
                    tokio::select! {
                        reply = &mut compacting => break reply.ok().flatten(),
                        () = cancel_token.cancelled(), if !cancel_notified => {
                            cancel_notified = true;
                            if matches!(
                                self.gateway
                                    .call(Command::CancelRunOf {
                                        thread,
                                        message: operation,
                                    })
                                    .await,
                                Some(Reply::Ok)
                            ) {
                                stopped = true;
                            }
                        }
                        () = tokio::time::sleep(POLL), if cancel_notified && !stopped => {
                            if matches!(
                                self.gateway
                                    .call(Command::CancelRunOf {
                                        thread,
                                        message: operation,
                                    })
                                    .await,
                                Some(Reply::Ok)
                            ) {
                                stopped = true;
                            }
                        }
                    }
                };
                handle.set_origin(None);

                match reply {
                    Some(Reply::Thread(_)) | Some(Reply::Ok) => {
                        "Conversation compacted.".to_owned()
                    }
                    Some(Reply::Error(report)) if report.kind == ErrorKind::Cancelled => {
                        return Ok(StopReason::Cancelled);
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

/// Emit `available_commands_update` for an attached session whose thread
/// runs on `backend`: an external ACP agent manages its own model and
/// reasoning effort, so the commands that would be refused are not offered.
pub fn send_available_commands(
    connection: &Connection,
    session: &SessionId,
    backend: CodingBackend,
) {
    notify(
        connection,
        session,
        SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(available_commands(
            backend,
        ))),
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
    send_available_commands(connection, session, thread.backend);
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
