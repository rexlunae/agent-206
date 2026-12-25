//! The vault as a client's page uses it: one broker connection, spoken to in
//! the panel's own requests, with failures that name what a page reacts to.
use super::VaultError;
use a206_vault_channel::{Code, Failure, Reply, Request, Status, panel::unexpected};
use std::path::PathBuf;

/// Step-up and a pending two-factor enrollment belong to the connection, so
/// everything one window does shares a session.
#[derive(Clone)]
pub struct Session(super::Session);

fn failure(error: VaultError) -> Failure {
    let code = match &error {
        VaultError::Broker(a206_broker::ClientError::Broker(
            a206_broker::BrokerError::ImportFailure(report)
            | a206_broker::BrokerError::Channel(report),
        )) => {
            return Failure {
                code: Code::Other,
                report: report.clone(),
            };
        }
        VaultError::Broker(a206_broker::ClientError::Broker(error)) => {
            a206_broker::channel::code(error)
        }
        _ => Code::Other,
    };
    Failure {
        code,
        report: crate::error::report(&error),
    }
}

fn checked(reply: Reply) -> Result<Reply, Failure> {
    match reply {
        Reply::Error(error) => Err(error),
        reply => Ok(reply),
    }
}

impl Session {
    pub fn open(root: PathBuf) -> Self {
        Self(super::Session::open(root))
    }
    pub async fn call(&self, request: Request) -> Result<Reply, Failure> {
        if let Err(error) = a206_broker::channel::validate(&request) {
            return checked(a206_broker::channel::reply(Err(error)));
        }
        // The native opcode already exists. This editor specifically needs
        // v21's atomic metadata-size check, not a new native request variant.
        let minimum = match request {
            Request::SetCredentialPolicy { .. } => {
                a206_vault_channel::CREDENTIAL_POLICY_BROKER_VERSION
            }
            // The native requests these map to came with access lists.
            Request::AgentList { .. } | Request::SetAgentList { .. } => {
                a206_broker::AGENT_LIST_VERSION
            }
            _ => a206_broker::MIN_BROKER_VERSION,
        };
        let result = self
            .0
            .call_with_minimum(a206_broker::channel::request(request), minimum)
            .await
            .map_err(failure)?;
        checked(a206_broker::channel::reply(Ok(result)))
    }
    pub async fn status(&self) -> Result<Status, Failure> {
        match self.call(Request::Status).await? {
            Reply::Status(s) => Ok(s),
            _ => Err(unexpected()),
        }
    }
    /// Observe a running broker without undoing a deliberate stop.
    pub async fn status_if_running(&self) -> Result<Option<Status>, Failure> {
        self.0
            .status_if_running()
            .await
            .map(|value| value.map(a206_broker::channel::status))
            .map_err(failure)
    }
    pub async fn pair_gateway(&self) -> Result<(), Failure> {
        self.0.pair_gateway().await.map_err(failure)
    }
    /// Pair only a gateway that runs; `Ok(false)` when it does not.
    pub async fn pair_if_running(&self) -> Result<bool, Failure> {
        self.0.pair_if_running().await.map_err(failure)
    }
}

/// What the vault of the profile at `root` is while no broker runs: a
/// stopped broker holds no unlocked vault, so its vault reads as locked.
pub fn stopped(root: &std::path::Path) -> Status {
    Status {
        exists: a206_broker::vault_path(root).exists(),
        unlocked: false,
        totp_enrolled: None,
        agent_access: None,
        step_up_active: false,
        gateway_paired: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn structured_failures_keep_the_logged_reference_at_the_display_root() {
        let report = a206_core::ErrorReport::new(a206_core::ErrorKind::Storage, "partial copy")
            .with_correlation(uuid::Uuid::new_v4())
            .caused_by(a206_core::ErrorReport::new(
                a206_core::ErrorKind::PermissionDenied,
                "denied",
            ));
        for error in [
            a206_broker::BrokerError::ImportFailure(report.clone()),
            a206_broker::BrokerError::Channel(report.clone()),
        ] {
            let error = VaultError::Broker(a206_broker::ClientError::Broker(error));
            assert_eq!(failure(error).report, report);
        }
    }
}
