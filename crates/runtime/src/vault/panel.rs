//! The vault as a client's page uses it: one broker connection, spoken to in
//! the panel's own requests, with failures that name what a page reacts to.
use super::{VaultError, own};
use crate::environments::{Answer, Ask};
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
    /// Ask the main vault about its environments.
    pub async fn environments(&self, ask: Ask) -> Result<Answer, Failure> {
        use a206_broker::{Reply, Request};
        let request = match ask {
            Ask::List => Request::Environments,
            Ask::Create(draft) => Request::CreateEnvironment { draft },
            Ask::Change(id, draft) => Request::UpdateEnvironment { id, draft },
            Ask::Delete(id) => Request::DeleteEnvironment { id },
            Ask::Lock(id) => Request::LockEnvironment { id },
            Ask::LockAll => Request::LockEnvironments,
            Ask::Input(id) => Request::EnvironmentInput { id },
            Ask::Unlock(id) => {
                let unlocked = self.0.unlock_environment(id).await;
                return unlocked.map(|()| Answer::Done).map_err(failure);
            }
        };
        match self.environment_call(request).await? {
            Reply::Environments(all) => Ok(Answer::Listed(all)),
            Reply::Environment(record) => Ok(Answer::Kept(record)),
            Reply::Ok => Ok(Answer::Done),
            _ => Err(unexpected()),
        }
    }
    /// Ask what only the user's own programs may.
    pub async fn own(&self, ask: own::Ask) -> Result<own::Answer, Failure> {
        use a206_broker::{Reply, Request};
        let minimum = match ask {
            own::Ask::Leases | own::Ask::Decide { .. } | own::Ask::Revoke(_) => {
                a206_broker::LEASE_VERSION
            }
            own::Ask::Give { .. } => a206_broker::OWNER_VERSION,
            own::Ask::Reveal(_) => a206_broker::MIN_BROKER_VERSION,
        };
        let request = match ask {
            own::Ask::Leases => Request::Leases,
            own::Ask::Decide { lease, approve } => Request::DecideLease { id: lease, approve },
            own::Ask::Revoke(id) => Request::RevokeLease { id, lender: None },
            own::Ask::Give { credential, owner } => Request::SetOwner {
                name: credential,
                owner,
            },
            own::Ask::Reveal(name) => Request::Reveal { name },
        };
        let answer = self.0.call_with_minimum(request, minimum);
        match answer.await.map_err(failure)? {
            Reply::Leases(leases) => Ok(own::Answer::Leases(leases)),
            Reply::Value(value) => Ok(own::Answer::Value(own::parts(&value))),
            Reply::Ok => Ok(own::Answer::Done),
            _ => Err(unexpected()),
        }
    }
    /// Have the unlocked environment `id`, whose own vault `inner` is a
    /// session of, take the step-up made here: its vault has no password the
    /// user knows (ENV-015).
    pub async fn vouch(&self, id: uuid::Uuid, inner: &Self) -> Result<(), Failure> {
        use a206_broker::{Reply, Request};
        let vouch = self.environment_call(Request::VouchEnvironment { id });
        let Reply::EnvironmentVouch { token } = vouch.await? else {
            return Err(unexpected());
        };
        let step_up = inner.environment_call(Request::VouchedStepUp { token });
        step_up.await.map(drop)
    }
    /// Version 39 is the first that locks idle environments (ENV-021); an
    /// older broker would leave one open past its lock period.
    async fn environment_call(
        &self,
        request: a206_broker::Request,
    ) -> Result<a206_broker::Reply, Failure> {
        self.0
            .call_with_minimum(request, a206_broker::INACTIVITY_VERSION)
            .await
            .map_err(failure)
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
