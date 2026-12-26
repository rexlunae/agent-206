//! Conversion of runtime failures into protocol [`ErrorReport`]s.
//!
//! Each runtime module keeps its own `thiserror` enum whose causes stay in
//! `source()`. Where a failure is handled (a reply, a failed run or download)
//! it is captured once with [`report`], recorded with [`record`] and sent as
//! the report. Never stringify an error to carry it further.
use a206_core::{ErrorKind, ErrorReport};
use std::error::Error;

/// A runtime error type that knows the client-facing kind of its failure.
/// `None` defers to the error's causes, for wrappers that add only context.
/// A `#[error(transparent)]` variant hides its inner error from the source
/// chain, so it must return [`classify`] of that inner error itself.
pub trait Classified {
    fn kind(&self) -> Option<ErrorKind>;
}

/// Fail with `error` unless `condition` holds.
pub(crate) fn check<E>(condition: bool, error: E) -> Result<(), E> {
    if condition { Ok(()) } else { Err(error) }
}

/// Capture an error and its cause chain with runtime classifications.
/// URLs in transport errors are redacted: they can carry signed tokens.
pub fn report(error: &(dyn Error + 'static)) -> ErrorReport {
    let mut report = ErrorReport::capture(error, classify);
    redact(&mut report, error);
    report
}

/// Record a handled failure as a structured tracing event. The report, not the
/// raw error, is recorded so redaction applies to logs as well as clients.
pub fn record(operation: &'static str, report: &ErrorReport) {
    let error: &(dyn Error + 'static) = report;
    match report.kind {
        // Broken invariants and lost state are errors; the rest are expected outcomes.
        ErrorKind::Internal | ErrorKind::Storage => tracing::error!(
            operation,
            kind = ?report.kind,
            correlation = report.correlation.map(tracing::field::display),
            error,
            "operation failed"
        ),
        _ => tracing::warn!(
            operation,
            kind = ?report.kind,
            correlation = report.correlation.map(tracing::field::display),
            error,
            "operation failed"
        ),
    }
}

/// Capture and record in one step, for failures handled where they occur.
pub fn handle(operation: &'static str, error: &(dyn Error + 'static)) -> ErrorReport {
    let report = report(error);
    record(operation, &report);
    report
}

/// Capture and record a failure that belongs to a request, run or transfer,
/// tagging the report and the log event with that id.
pub fn correlated(
    operation: &'static str,
    correlation: uuid::Uuid,
    error: &(dyn Error + 'static),
) -> ErrorReport {
    let report = report(error).with_correlation(correlation);
    record(operation, &report);
    report
}

/// The kind of one link of an error chain, if the runtime knows it.
pub(crate) fn classify(error: &(dyn Error + 'static)) -> Option<ErrorKind> {
    macro_rules! classified {
        ($($error:ty),* $(,)?) => {$(
            if let Some(error) = error.downcast_ref::<$error>() {
                return error.kind();
            }
        )*};
    }
    classified!(
        crate::agent_profiles::ProfileError,
        crate::agent_teams::TeamError,
        crate::agents::AgentError,
        crate::app_tool::AppToolError,
        crate::attach::AttachError,
        a206_core::app::SettingError,
        crate::backends::BackendError,
        crate::backends::proxy::ProxyError,
        crate::client::ClientError,
        crate::connection::ConnectionError,
        crate::control::ControlError,
        crate::doctor::DoctorError,
        crate::doctor::RepairError,
        crate::download_tool::DownloadToolError,
        crate::hub::HubError,
        crate::exec_tool::ExecError,
        crate::exec_tool::programs::ProgramsError,
        crate::gateway::browse::BrowseError,
        crate::prompt_tool::PromptError,
        crate::folder_tool::FolderRequestError,
        crate::folders::FolderError,
        crate::gateway::trust::TrustError,
        crate::extension_list_tool::ListError,
        crate::propose_tool::ProposeError,
        crate::gateway::GatewayError,
        crate::forge::ForgeToolError,
        crate::git_remote::RemoteError,
        crate::joshua::JoshuaError,
        crate::messengers::MessengerError,
        crate::network::DownloadError,
        crate::process::ProcessError,
        crate::provider::EndpointError,
        crate::provider::PresetError,
        crate::provider::ProviderError,
        crate::service::ServiceError,
        crate::store::StoreError,
        crate::tool_calls::ArgumentError,
        crate::tool_calls::StreamError,
        crate::tools::OfferError,
        crate::gateway::RunError,
        crate::gateway::ToolError,
        crate::gateway::CompactionError,
        crate::instructions::InstructionError,
        crate::imports::ReaderError,
        crate::images::ImageError,
        a206_import::ImportError,
        crate::transport::FrameError,
        crate::transport::LaunchError,
        crate::transport::SshEndpointError,
        crate::vault::VaultError,
        crate::web::SignInError,
        crate::web::TlsError,
        crate::web::WebError,
        crate::web::compat::CompatBackendError,
        a206_broker::BrokerError,
        a206_broker::ClientError,
        crate::extension_host::ExtensionError,
        crate::extension_host::HostCause,
        Box<crate::extension_host::HostCause>,
        crate::extension_host::packages::PackageError,
        crate::extension_tools::ExtensionToolError,
        crate::mcp_tools::McpToolError,
        crate::skill_tool::SkillToolError,
        crate::delegation_tool::DelegationToolError,
        crate::gateway::DelegatorError,
        crate::schedule::ScheduleError,
        crate::schedule_tool::ScheduleToolError,
        crate::plan_tool::PlanToolError,
        crate::status_tool::StatusError,
        crate::credential_tool::CredentialToolError,
        crate::ticket_tool::TicketToolError,
        crate::trigger_tool::TriggerToolError,
        crate::graph::GraphError,
        crate::graph_tool::GraphToolError,
        crate::search_tool::SearchToolError,
        a206_extensions::abi::HostFailure,
        a206_mcp::McpError,
        a206_skills::SkillError,
        a206_output_rules::RulesError,
        a206_output_rules::PatternError,
        a206_protocol::Error,
        a206_sandbox::SandboxError,
        a206_sandbox::StartError,
        reqwest::Error,
    );
    if let Some(kind) = a206_extensions::classify(error) {
        return Some(kind);
    }
    if error.is::<tokio::time::error::Elapsed>() {
        return Some(ErrorKind::Timeout);
    }
    if error.is::<rusqlite::Error>() {
        return Some(ErrorKind::Storage);
    }
    if error.is::<rmp_serde::decode::Error>() || error.is::<rmp_serde::encode::Error>() {
        return Some(ErrorKind::Protocol);
    }
    None
}

impl Classified for a206_mcp::McpError {
    fn kind(&self) -> Option<ErrorKind> {
        use a206_mcp::McpError::*;
        Some(match self {
            Name
            | DuplicateName
            | RelativePath
            | Nul
            | Environment
            | ReservedEnvironment { .. }
            | Capability { .. }
            | WriteWithoutRead
            | ProjectRequired
            | ProjectUnused
            | TimeoutRange { .. }
            | RemoteUrl
            | RemoteFields
            | RemoteCapabilities
            | CredentialName
            | Placement(_)
            | NonUtf8Path
            | UnknownTool
            | InvalidResourceUri
            | UnknownPrompt
            | InvalidSamplingRequest
            | InvalidElicitationRequest => ErrorKind::InvalidRequest,
            // Absent and unreadable paths need different recovery; the I/O cause decides.
            Missing { .. } => return None,
            Setup(_) | Helper(_) | ProcessId => ErrorKind::Internal,
            // The sandbox's own errors know their kinds.
            Sandbox(_) | SandboxStart(_) => return None,
            Unsupported | Spawn(_) | NotConnected | Exited => ErrorKind::Unavailable,
            Initialize(_)
            | Service(_)
            | Schema(_)
            | TooManyTools { .. }
            | TooManyResources { .. }
            | TooManyPrompts { .. }
            | ListingTooLarge { .. }
            | OutputTooLarge { .. } => ErrorKind::Protocol,
            Timeout(_) => ErrorKind::Timeout,
            Abandoned => ErrorKind::Cancelled,
            Disabled
            | ToolDenied
            | ApprovalRequired
            | Denied { .. }
            | ProjectMismatch
            | Revoked
            | SamplingDenied
            | SamplingModelNotAllowed
            | SamplingBudgetExceeded { .. }
            | ElicitationAgentForbidden => ErrorKind::PermissionDenied,
            Sse(err) => match err {
                a206_mcp::SseFrameError::Unsupported
                | a206_mcp::SseFrameError::Carrier { .. }
                | a206_mcp::SseFrameError::SessionExpired => ErrorKind::Unavailable,
                a206_mcp::SseFrameError::HttpStatus { status: 401 | 403 } => {
                    ErrorKind::PermissionDenied
                }
                _ => ErrorKind::Protocol,
            },
            OAuth(err) => match err {
                a206_mcp::OAuthError::NonPublicEndpoint
                | a206_mcp::OAuthError::InsecureEndpoint
                | a206_mcp::OAuthError::ResourceOriginMismatch
                | a206_mcp::OAuthError::IssuerMismatch
                | a206_mcp::OAuthError::PkceS256Unsupported
                | a206_mcp::OAuthError::StateMismatch => ErrorKind::PermissionDenied,
                a206_mcp::OAuthError::Entropy => ErrorKind::Internal,
                a206_mcp::OAuthError::InvalidMetadata(_)
                | a206_mcp::OAuthError::MetadataTooLarge { .. }
                | a206_mcp::OAuthError::MissingAuthorizationServer
                | a206_mcp::OAuthError::InvalidTokenResponse => ErrorKind::Protocol,
                _ => ErrorKind::InvalidRequest,
            },
            App(err) => match err {
                a206_mcp::McpAppError::ForbiddenSandboxFlag { .. }
                | a206_mcp::McpAppError::BridgePrivilegeEscalation { .. }
                | a206_mcp::McpAppError::BridgeMethodForbidden { .. } => {
                    ErrorKind::PermissionDenied
                }
                _ => ErrorKind::InvalidRequest,
            },
        })
    }
}

impl Classified for a206_skills::SkillError {
    fn kind(&self) -> Option<ErrorKind> {
        use a206_skills::SkillError::*;
        Some(match self {
            Directory(_) | Read(_) => return None,
            NotFound => ErrorKind::NotFound,
            Name | Path | PackageLimit | TooMany { .. } | TooLarge { .. } | FileTooLarge { .. } => {
                ErrorKind::InvalidRequest
            }
            NotText(_) | NoFrontmatter | Frontmatter(_) | Metadata(_) | NameMismatch
            | Unreviewed => ErrorKind::InvalidRequest,
            Disabled | Changed | Linked { .. } => ErrorKind::PermissionDenied,
        })
    }
}

impl Classified for a206_output_rules::RulesError {
    fn kind(&self) -> Option<ErrorKind> {
        use a206_output_rules::RulesError::*;
        Some(match self {
            // Absent and unreadable files need different recovery; the I/O cause decides.
            Directory { .. } | Read { .. } => return None,
            TooLarge { .. }
            | Parse { .. }
            | MissingId { .. }
            | TooLong { .. }
            | Summary { .. }
            | Pattern { .. }
            | Duplicate { .. }
            | TooMany => ErrorKind::InvalidRequest,
        })
    }
}
impl Classified for a206_output_rules::PatternError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(ErrorKind::InvalidRequest)
    }
}

impl Classified for a206_sandbox::SandboxError {
    fn kind(&self) -> Option<ErrorKind> {
        a206_sandbox::SandboxError::kind(self)
    }
}
impl Classified for a206_sandbox::StartError {
    fn kind(&self) -> Option<ErrorKind> {
        a206_sandbox::StartError::kind(self)
    }
}

impl Classified for a206_broker::BrokerError {
    fn kind(&self) -> Option<ErrorKind> {
        use a206_broker::{BrokerError as B, UpstreamFailure as U};
        Some(match self {
            B::ImportFailure(report) => report.kind,
            B::Locked
            | B::NoVault
            | B::LockedOut { .. }
            | B::GatewayNotPaired
            | B::TotpRemovalUnavailable => ErrorKind::Unavailable,
            B::AuthenticationFailed
            | B::TotpRequired
            | B::ClockDrift { .. }
            | B::TotpReplayed
            | B::StepUpRequired
            | B::Forbidden
            | B::Denied(_) => ErrorKind::PermissionDenied,
            B::NoPendingEnrollment
            | B::AlreadyExists
            | B::AgentListChanged
            | B::VaultExists
            | B::ImportReviewUnavailable
            | B::ImportSourceChanged => ErrorKind::Conflict,
            B::NotFound => ErrorKind::NotFound,
            B::Invalid(_) | B::SshKey(_) => ErrorKind::InvalidRequest,
            B::Channel(_) => ErrorKind::Protocol,
            B::Vault(_) => ErrorKind::Storage,
            B::Upstream(U::Timeout) => ErrorKind::Timeout,
            B::Upstream(U::Connect) => ErrorKind::Unavailable,
            B::Upstream(_) => ErrorKind::Provider,
            B::Environment(failure) => {
                use a206_broker::EnvironmentFailure as E;
                match failure {
                    E::Draft(_) => ErrorKind::InvalidRequest,
                    E::NameTaken | E::TooMany => ErrorKind::Conflict,
                    E::NotFound => ErrorKind::NotFound,
                    E::Sealed => ErrorKind::PermissionDenied,
                    E::Start | E::Open | E::Locked | E::Relay => ErrorKind::Unavailable,
                    E::UnsharableKey => ErrorKind::InvalidRequest,
                    E::Remove => ErrorKind::Storage,
                }
            }
            B::Lease(refusal) => {
                use a206_vault::LeaseRefusal as L;
                match refusal {
                    L::NotLender | L::NotYours => ErrorKind::PermissionDenied,
                    L::NotFound => ErrorKind::NotFound,
                    L::NotPending
                    | L::Ended
                    | L::TooMany
                    | L::IdTaken
                    | L::Withdrawn
                    | L::AlreadyLent => ErrorKind::Conflict,
                    L::ToItself
                    | L::Recipient
                    | L::Destinations
                    | L::Expiry
                    | L::MaxUses
                    | L::BusinessCase => ErrorKind::InvalidRequest,
                }
            }
        })
    }
}
impl Classified for a206_broker::ClientError {
    fn kind(&self) -> Option<ErrorKind> {
        use a206_broker::ClientError as C;
        match self {
            C::Io(_) | C::Closed => Some(ErrorKind::Unavailable),
            C::Protocol(_) | C::Stream(_) => Some(ErrorKind::Protocol),
            // The provider layer falls back before this can reach a client.
            C::StreamUnsupported | C::SocketUnsupported => Some(ErrorKind::Unavailable),
            C::McpUnsupported => Some(ErrorKind::Unavailable),
            // Reviewed migration must never fall back to unguarded import.
            C::ReviewedImportUnsupported | C::CredentialsUnsupported => {
                Some(ErrorKind::Unavailable)
            }
            C::SocketMessage => Some(ErrorKind::InvalidRequest),
            // `transparent` hides the reply from the chain, so classify it here.
            C::Broker(reply) => reply.kind(),
        }
    }
}
impl Classified for a206_protocol::Error {
    fn kind(&self) -> Option<ErrorKind> {
        Some(ErrorKind::Protocol)
    }
}
impl Classified for reqwest::Error {
    fn kind(&self) -> Option<ErrorKind> {
        Some(if self.is_timeout() {
            ErrorKind::Timeout
        } else if self.is_connect() {
            ErrorKind::Unavailable
        } else {
            ErrorKind::Provider
        })
    }
}

fn redact(report: &mut ErrorReport, error: &(dyn Error + 'static)) {
    let urls: Vec<String> = std::iter::successors(Some(error), |&link| link.source())
        .filter_map(|link| link.downcast_ref::<reqwest::Error>()?.url())
        .map(|url| url.as_str().to_owned())
        .collect();
    // Outer links can quote an inner message, so every link is redacted.
    let mut link = Some(report);
    while let Some(entry) = link {
        for url in &urls {
            entry.message = entry.message.replace(url, "<redacted URL>");
        }
        link = entry.source.as_deref_mut();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A caller's context around a cause, as runtime modules add it.
    #[derive(Debug, thiserror::Error)]
    enum Context {
        #[error("could not write the settings file")]
        Write(#[source] std::io::Error),
        #[error("download failed")]
        Download(#[source] reqwest::Error),
    }

    #[test]
    fn context_chain_survives_capture() {
        let detail = uuid::Uuid::new_v4().to_string();
        let error = Context::Write(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            detail.clone(),
        ));
        let report = report(&error);
        assert_eq!(report.kind, ErrorKind::PermissionDenied);
        assert_eq!(report.message, "could not write the settings file");
        assert_eq!(report.causes().next().unwrap().message, detail);
        assert_eq!(
            report.detail(),
            format!("could not write the settings file: {detail}")
        );
    }

    #[test]
    fn explicit_kinds_survive_added_context() {
        use crate::{gateway::GatewayError, store::StoreError};
        let wrapped = report(&GatewayError::Receipt(StoreError::ThreadNotFound));
        assert_eq!(wrapped.kind, ErrorKind::NotFound);
        assert_eq!(wrapped.chain().count(), 2);
        // A transparent wrapper is not a link of its own, but keeps the inner kind.
        let transparent = report(&GatewayError::Store(StoreError::ThreadNotFound));
        assert_eq!(transparent.kind, ErrorKind::NotFound);
        assert_eq!(transparent.chain().count(), 1);
        let poisoned = report(&GatewayError::Poisoned { lock: "state" });
        assert_eq!(poisoned.kind, ErrorKind::Internal);
    }

    #[test]
    fn missing_paths_keep_their_io_kind() {
        use std::io::{Error, ErrorKind as Io};
        for (io, kind) in [
            (Io::NotFound, ErrorKind::NotFound),
            (Io::PermissionDenied, ErrorKind::PermissionDenied),
        ] {
            let backend = crate::backends::BackendError::Missing {
                what: crate::backends::MissingPath::Executable,
                path: std::path::PathBuf::from("/opt/missing/agy"),
                source: Error::from(io),
            };
            assert_eq!(report(&backend).kind, kind);
            let model = crate::joshua::JoshuaError::MissingModel(Error::from(io));
            assert_eq!(report(&model).kind, kind);
        }
    }

    #[test]
    fn broker_failures_keep_their_kind() {
        let denied = crate::provider::ProviderError::Broker(a206_broker::ClientError::from(
            a206_broker::BrokerError::StepUpRequired,
        ));
        assert_eq!(report(&denied).kind, ErrorKind::PermissionDenied);
        for (failure, kind) in [
            (a206_broker::UpstreamFailure::Timeout, ErrorKind::Timeout),
            (
                a206_broker::UpstreamFailure::Connect,
                ErrorKind::Unavailable,
            ),
            (a206_broker::UpstreamFailure::Transfer, ErrorKind::Provider),
        ] {
            let upstream =
                a206_broker::ClientError::from(a206_broker::BrokerError::Upstream(failure));
            assert_eq!(report(&upstream).kind, kind);
        }
        let offline =
            a206_broker::ClientError::from(std::io::Error::from(std::io::ErrorKind::NotFound));
        let offline = report(&offline);
        assert_eq!(offline.kind, ErrorKind::Unavailable);
        assert_eq!(offline.chain().count(), 2, "{offline:#}");
    }

    #[test]
    fn recorded_events_keep_the_cause_chain() {
        use std::sync::{Arc, Mutex};
        #[derive(Clone, Default)]
        struct Buffer(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Buffer {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let buffer = Buffer::default();
        let writer = buffer.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let cause = uuid::Uuid::new_v4().to_string();
        let correlation = uuid::Uuid::new_v4();
        let error = Context::Write(std::io::Error::other(cause.clone()));
        tracing::subscriber::with_default(subscriber, || {
            correlated("save_settings", correlation, &error);
        });
        let logged = String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap();
        assert!(
            logged.contains("could not write the settings file"),
            "{logged}"
        );
        assert!(logged.contains(&cause), "{logged}");
        assert!(logged.contains(&correlation.to_string()), "{logged}");
    }

    #[tokio::test]
    async fn rejected_download_urls_do_not_reveal_their_query() {
        let secret = uuid::Uuid::new_v4().simple().to_string();
        for source in [
            format!("https://exa mple.com/model?token={secret}"),
            format!("https://[::1/model?token={secret}"),
            format!("http://example.com/model?token={secret}"),
            format!("https://user@example.com/model?token={secret}"),
            format!("https://example.com:8443/model?token={secret}"),
        ] {
            let error = crate::network::public_get(&source).await.unwrap_err();
            let report = report(&error);
            assert!(!report.detail().contains(&secret), "{}", report.detail());
        }
    }

    #[tokio::test]
    async fn transport_errors_do_not_reveal_urls() {
        let secret = uuid::Uuid::new_v4().simple().to_string();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let error = Context::Download(
            reqwest::get(format!("http://{address}/download?token={secret}"))
                .await
                .unwrap_err(),
        );
        let report = report(&error);
        assert_eq!(report.kind, ErrorKind::Unavailable);
        assert!(!report.detail().contains(&secret), "{}", report.detail());
    }
}
