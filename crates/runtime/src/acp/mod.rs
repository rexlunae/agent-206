//! Agent 206 as an ACP v1 agent: editors such as Zed drive one pinned
//! conversation (`INT-017`) or multiple gateway conversations (`INT-018`) over
//! the Agent Client Protocol (v1, official SDK).
//!
//! Every session operation executes strictly through the gateway [`Command`]
//! API: grants, mode ceilings, live API-catalog model validation, tool
//! approvals (single-use approval ID + exact argument digest) and `ask_user`
//! elicitation answers never bypass gateway policy. The editor gets no client
//! filesystem, terminal or MCP installation authority.
mod protocol;
mod session;
#[cfg(test)]
mod tests;

pub use protocol::{SetSessionModelRequest, SetSessionModelResponse};

use a206_core::{Command, Id, Reply};
use agent_client_protocol::schema::{ProtocolVersion, v1::*};
use agent_client_protocol::{Agent, ConnectTo, Stdio};
use session::ServerState;
use std::sync::Arc;

/// The ACP connection failed or closed with an error.
#[derive(Debug, thiserror::Error)]
#[error("ACP connection failed")]
pub struct AcpError(#[source] agent_client_protocol::Error);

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

/// Serve ACP v1 on this process's standard streams.
///
/// When `thread` is `Some(id)`, the connection is confined strictly to that
/// existing conversation (`INT-017`). When `thread` is `None`, full
/// multi-session ACP v1 is served across conversations visible on the gateway
/// (`INT-018`).
pub async fn serve(client: crate::client::Client, thread: Option<Id>) -> Result<(), AcpError> {
    serve_on(client, thread, Stdio::new()).await
}

/// Serve ACP v1 on `transport`.
pub async fn serve_on<G: Gateway>(
    gateway: G,
    thread: Option<Id>,
    transport: impl ConnectTo<Agent> + 'static,
) -> Result<(), AcpError> {
    let state = Arc::new(ServerState::new(gateway, thread));

    let s_init = Arc::clone(&state);
    let s_list = Arc::clone(&state);
    let s_new = Arc::clone(&state);
    let s_load = Arc::clone(&state);
    let s_resume = Arc::clone(&state);
    let s_fork = Arc::clone(&state);
    let s_close = Arc::clone(&state);
    let s_mode = Arc::clone(&state);
    let s_model = Arc::clone(&state);
    let s_config = Arc::clone(&state);
    let s_prompt = Arc::clone(&state);
    let s_cancel = Arc::clone(&state);

    Agent
        .builder()
        .name("Agent 206")
        .on_receive_request(
            async move |request: InitializeRequest, responder, _connection| {
                s_init.record_client_capabilities(request.client_capabilities);
                let mut sessions = SessionCapabilities::new()
                    .list(SessionListCapabilities::new())
                    .resume(SessionResumeCapabilities::new())
                    .close(SessionCloseCapabilities::new());
                if s_init.pinned.is_none() {
                    sessions = sessions.fork(SessionForkCapabilities::new());
                }
                let capabilities = AgentCapabilities::new()
                    .load_session(true)
                    .prompt_capabilities(
                        PromptCapabilities::new().image(true).embedded_context(true),
                    )
                    .session_capabilities(sessions);
                let info =
                    Implementation::new("agent206", env!("CARGO_PKG_VERSION")).title("Agent 206");
                responder.respond(
                    InitializeResponse::new(ProtocolVersion::V1)
                        .agent_info(info)
                        .agent_capabilities(capabilities),
                )
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: ListSessionsRequest, responder, _connection| match s_list
                .list_sessions(request)
                .await
            {
                Ok(response) => responder.respond(response),
                Err(error) => responder.respond_with_error(error.into_rpc()),
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: NewSessionRequest, responder, connection| match s_new
                .new_session(request)
                .await
            {
                Ok((response, session_id)) => {
                    responder.respond(response)?;
                    s_new
                        .send_available_commands(&connection, &session_id)
                        .await;
                    Ok(())
                }
                Err(error) => responder.respond_with_error(error.into_rpc()),
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: LoadSessionRequest, responder, connection| match s_load
                .load_session(request, &connection)
                .await
            {
                Ok(response) => responder.respond(response),
                Err(error) => responder.respond_with_error(error.into_rpc()),
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: ResumeSessionRequest, responder, connection| match s_resume
                .resume_session(request)
                .await
            {
                Ok((response, session_id)) => {
                    responder.respond(response)?;
                    s_resume
                        .send_available_commands(&connection, &session_id)
                        .await;
                    Ok(())
                }
                Err(error) => responder.respond_with_error(error.into_rpc()),
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: ForkSessionRequest, responder, connection| match s_fork
                .fork_session(request)
                .await
            {
                Ok((response, session_id)) => {
                    responder.respond(response)?;
                    s_fork
                        .send_available_commands(&connection, &session_id)
                        .await;
                    Ok(())
                }
                Err(error) => responder.respond_with_error(error.into_rpc()),
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: CloseSessionRequest, responder, _connection| match s_close
                .close_session(request)
                .await
            {
                Ok(response) => responder.respond(response),
                Err(error) => responder.respond_with_error(error.into_rpc()),
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: SetSessionModeRequest, responder, connection| match s_mode
                .set_mode(request, &connection)
                .await
            {
                Ok(response) => responder.respond(response),
                Err(error) => responder.respond_with_error(error.into_rpc()),
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: SetSessionModelRequest, responder, connection| match s_model
                .set_model(request, &connection)
                .await
            {
                Ok(response) => responder.respond(response),
                Err(error) => responder.respond_with_error(error.into_rpc()),
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: SetSessionConfigOptionRequest, responder, connection| {
                match s_config.set_config_option(request, &connection).await {
                    Ok(response) => responder.respond(response),
                    Err(error) => responder.respond_with_error(error.into_rpc()),
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: PromptRequest, responder, connection| {
                // Prompts run until their reply finishes; keep the dispatch loop
                // free for cancellation, approvals, elicitations and concurrent sessions.
                let state = Arc::clone(&s_prompt);
                let task_connection = connection.clone();
                connection.spawn(async move {
                    match state.run_prompt(request, &task_connection).await {
                        Ok(stop) => responder.respond(PromptResponse::new(stop)),
                        Err(error) => responder.respond_with_error(error),
                    }
                })
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            async move |request: CancelNotification, _connection| {
                s_cancel.cancel_session(&request.session_id);
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_to(transport)
        .await
        .map_err(AcpError)
}
