//! One conversion for the native and encrypted setup surfaces.
use crate::{BrokerError, Reply, Request, WireSecret};
use a206_core::{ErrorKind, ErrorReport};
use a206_vault_channel as wire;
/// At the broker's wire boundary, retain the crypto/protocol cause chain as a
/// structured report; never replace an authentication failure with prose alone.
pub(crate) fn channel_error(error: wire::Error) -> BrokerError {
    fn report(error: &(dyn std::error::Error + 'static), depth: usize) -> ErrorReport {
        let mut value = ErrorReport::new(ErrorKind::Protocol, error.to_string());
        if depth < a206_core::error::MAX_CHAIN {
            value.source = error
                .source()
                .map(|source| Box::new(report(source, depth + 1)));
        }
        value
    }
    tracing::warn!(
        error = &error as &dyn std::error::Error,
        "vault channel refused a message"
    );
    BrokerError::Channel(report(&error, 0).with_correlation(uuid::Uuid::new_v4()))
}
fn secret(value: wire::Secret) -> WireSecret {
    WireSecret::new(value.expose().to_owned())
}
fn text(value: wire::Secret) -> String {
    value.expose().to_owned()
}
/// Validate panel-only constraints before mapping to compatible native opcodes.
/// Native CLI destination normalization is an older, separate contract.
pub fn validate(value: &wire::Request) -> Result<(), BrokerError> {
    if let wire::Request::SetCredentialPolicy {
        policy: wire::AccessPolicy::SkillOnly(scopes) | wire::AccessPolicy::TriggerOnly(scopes),
        ..
    } = value
        && (scopes.len() > wire::MAX_POLICY_SCOPES
            || scopes.iter().any(|scope| {
                scope.is_empty()
                    || scope.len() > wire::MAX_POLICY_SCOPE_BYTES
                    || scope.chars().any(char::is_control)
            }))
    {
        return Err(BrokerError::Invalid(
            crate::InvalidRequest::CredentialPolicy,
        ));
    }
    // Each list fits the panel's message, so the reply never outgrows it.
    if let wire::Request::SetAgentList {
        expected, agents, ..
    } = value
        && !(wire::panel_carries(expected) && wire::panel_carries(agents))
    {
        return Err(BrokerError::Invalid(crate::InvalidRequest::PanelAgentList));
    }
    if let wire::Request::SetCredentialDestinations { destinations, .. } = value {
        for destination in destinations {
            if destination.len() > wire::MAX_CREDENTIAL_DESTINATION_BYTES
                || destination.chars().any(char::is_whitespace)
            {
                return Err(BrokerError::Invalid(crate::InvalidRequest::Destination));
            }
            let url = url::Url::parse(destination)
                .map_err(|_| BrokerError::Invalid(crate::InvalidRequest::Destination))?;
            if !matches!(url.path(), "" | "/") || url.query().is_some() || url.fragment().is_some()
            {
                return Err(BrokerError::Invalid(crate::InvalidRequest::Destination));
            }
        }
    }
    Ok(())
}
pub fn request(value: wire::Request) -> Request {
    match value {
        wire::Request::CredentialPage {
            version,
            after,
            limit,
        } => Request::CredentialPage {
            version,
            after,
            limit,
        },
        wire::Request::AddApiKey {
            version,
            name,
            label,
            destinations,
            value,
        } => Request::AddApiKey(crate::ApiKeyInput {
            version,
            name,
            label,
            destinations,
            value: secret(value),
        }),
        wire::Request::Status => Request::Status,
        wire::Request::ReviewVaultImport { version, source } => {
            Request::ReviewVaultImport { version, source }
        }
        wire::Request::ApplyVaultImport {
            version,
            review,
            password,
            totp,
        } => Request::ApplyVaultImport {
            version,
            review,
            password: secret(password),
            totp: totp.map(secret),
        },
        wire::Request::CancelVaultImport { version } => Request::CancelVaultImport { version },
        wire::Request::Unlock {
            password,
            totp,
            create,
        } => Request::Unlock {
            password: secret(password),
            totp: totp.map(text),
            create,
        },
        wire::Request::Lock => Request::Lock,
        wire::Request::StepUp { password, totp } => Request::StepUp {
            password: password.map(secret),
            totp: totp.map(text),
        },
        wire::Request::BeginTotp { account } => Request::BeginTotp { account },
        wire::Request::ConfirmTotp { code } => Request::ConfirmTotp { code: text(code) },
        wire::Request::CancelTotp => Request::CancelTotp,
        wire::Request::RemoveTotp { password, code } => Request::RemoveTotp {
            password: secret(password),
            code: text(code),
        },
        wire::Request::PairGateway => Request::PairGateway,
        wire::Request::SetAgentAccess { enabled } => Request::SetAgentAccess { enabled },
        wire::Request::DeleteCredential { name } => Request::DeleteCredential { name },
        wire::Request::SetCredentialDisabled { name, disabled } => Request::UpdateCredential {
            name,
            policy: None,
            disabled: Some(disabled),
            destinations: None,
        },
        wire::Request::SetCredentialDestinations { name, destinations } => {
            Request::UpdateCredential {
                name,
                policy: None,
                disabled: None,
                destinations: Some(destinations),
            }
        }
        wire::Request::SetCredentialPolicy { name, policy } => Request::UpdateCredential {
            name,
            policy: Some(policy),
            disabled: None,
            destinations: None,
        },
        wire::Request::AgentList { name } => Request::AgentList { name },
        wire::Request::SetAgentList {
            name,
            incarnation,
            expected,
            agents,
        } => Request::SetAgentList {
            name,
            incarnation,
            expected,
            agents,
        },
    }
}
pub fn code(error: &BrokerError) -> wire::Code {
    match error {
        BrokerError::ImportReviewUnavailable => wire::Code::ImportReviewUnavailable,
        BrokerError::ImportSourceChanged => wire::Code::ImportSourceChanged,
        BrokerError::TotpRequired => wire::Code::TotpRequired,
        BrokerError::TotpReplayed => wire::Code::TotpReplayed,
        BrokerError::StepUpRequired => wire::Code::StepUpRequired,
        BrokerError::AuthenticationFailed => wire::Code::AuthenticationFailed,
        BrokerError::ClockDrift { .. } => wire::Code::ClockDrift,
        BrokerError::TotpRemovalUnavailable => wire::Code::TotpRemovalUnavailable,
        _ => wire::Code::Other,
    }
}
pub fn reply(result: Result<Reply, BrokerError>) -> wire::Reply {
    match result {
        Ok(Reply::Error(BrokerError::ImportFailure(report) | BrokerError::Channel(report)))
        | Err(BrokerError::ImportFailure(report) | BrokerError::Channel(report)) => {
            wire::Reply::Error(wire::Failure {
                code: wire::Code::Other,
                report,
            })
        }
        Ok(Reply::Ok) => wire::Reply::Ok,
        Ok(Reply::CredentialPage(page)) => wire::Reply::CredentialPage(page),
        Ok(Reply::AgentList {
            incarnation,
            agents,
        }) if wire::panel_carries(&agents) => wire::Reply::AgentList {
            incarnation,
            agents,
        },
        // Sealed, it would not fit one message; the trusted CLI shows it.
        Ok(Reply::AgentList { .. }) => wire::Reply::Error(wire::Failure {
            code: wire::Code::Other,
            report: ErrorReport::new(
                ErrorKind::Unavailable,
                "this access list is too long for the panel; use `agent206 vault agents` to see and change it",
            ),
        }),
        Ok(Reply::VaultImportReview(review)) => wire::Reply::VaultImportReview(review),
        Ok(Reply::VaultImportApplied(applied)) => wire::Reply::VaultImportApplied(applied),
        Ok(Reply::Status(s)) => wire::Reply::Status(status(s)),
        Ok(Reply::TotpEnrollment {
            otpauth_url,
            manual_key,
            expires_at,
        }) => wire::Reply::TotpEnrollment {
            otpauth_url: wire::Secret::new(otpauth_url.expose().to_owned()),
            manual_key: wire::Secret::new(manual_key.expose().to_owned()),
            expires_at,
        },
        Ok(Reply::GatewayPairing { token }) => wire::Reply::GatewayPairing {
            token: wire::Secret::new(token.expose().to_owned()),
        },
        Ok(Reply::Error(error)) | Err(error) => {
            let kind = match &error {
                BrokerError::Locked
                | BrokerError::NoVault
                | BrokerError::GatewayNotPaired
                | BrokerError::TotpRemovalUnavailable => ErrorKind::Unavailable,
                BrokerError::NoPendingEnrollment
                | BrokerError::AlreadyExists
                | BrokerError::AgentListChanged
                | BrokerError::VaultExists => ErrorKind::Conflict,
                BrokerError::ImportReviewUnavailable | BrokerError::ImportSourceChanged => {
                    ErrorKind::Conflict
                }
                BrokerError::Invalid(_) | BrokerError::SshKey(_) => ErrorKind::InvalidRequest,
                BrokerError::Channel(_) => ErrorKind::Protocol,
                BrokerError::NotFound | BrokerError::Lease(a206_vault::LeaseRefusal::NotFound) => {
                    ErrorKind::NotFound
                }
                BrokerError::Lease(
                    a206_vault::LeaseRefusal::NotPending
                    | a206_vault::LeaseRefusal::Ended
                    | a206_vault::LeaseRefusal::TooMany
                    | a206_vault::LeaseRefusal::IdTaken
                    | a206_vault::LeaseRefusal::Withdrawn
                    | a206_vault::LeaseRefusal::AlreadyLent,
                ) => ErrorKind::Conflict,
                BrokerError::Lease(
                    a206_vault::LeaseRefusal::NotLender | a206_vault::LeaseRefusal::NotYours,
                ) => ErrorKind::PermissionDenied,
                BrokerError::Lease(_) => ErrorKind::InvalidRequest,
                BrokerError::Vault(_) => ErrorKind::Storage,
                BrokerError::Upstream(_) => ErrorKind::Provider,
                _ => ErrorKind::PermissionDenied,
            };
            let mut report = ErrorReport::new(kind, error.to_string());
            // Preserve typed error causes across the encrypted boundary.
            fn causes(
                error: &(dyn std::error::Error + 'static),
                depth: usize,
            ) -> Option<ErrorReport> {
                if depth == a206_core::error::MAX_CHAIN {
                    return None;
                }
                error.source().map(|source| {
                    let mut report = ErrorReport::new(ErrorKind::Other, source.to_string());
                    report.source = causes(source, depth + 1).map(Box::new);
                    report
                })
            }
            report.source = causes(&error, 0).map(Box::new);
            wire::Reply::Error(wire::Failure {
                code: code(&error),
                report: report.with_correlation(uuid::Uuid::new_v4()),
            })
        }
        Ok(_) => wire::Reply::Error(wire::Failure {
            code: wire::Code::Other,
            report: ErrorReport::new(ErrorKind::Protocol, "unexpected vault setup reply"),
        }),
    }
}

/// Public setup facts shared by the native and encrypted surfaces.
pub fn status(s: crate::BrokerStatus) -> wire::Status {
    wire::Status {
        exists: s.exists,
        unlocked: s.unlocked,
        totp_enrolled: s.totp_enrolled,
        agent_access: s.agent_access,
        step_up_active: s.step_up_active,
        gateway_paired: s.gateway_paired,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn authenticator_removal_maps_both_factors_to_the_existing_native_request() {
        let password = uuid::Uuid::new_v4().to_string();
        let code = uuid::Uuid::new_v4().to_string();
        let value = wire::Request::RemoveTotp {
            password: wire::Secret::new(password.clone()),
            code: wire::Secret::new(code.clone()),
        };
        let debug = format!("{value:?}");
        assert!(!debug.contains(&password));
        assert!(!debug.contains(&code));
        let Request::RemoveTotp {
            password: actual_password,
            code: actual_code,
        } = request(value)
        else {
            panic!()
        };
        assert_eq!(actual_password.expose(), password);
        assert_eq!(actual_code, code);
    }
    #[test]
    fn channel_failures_preserve_root_kind_cause_and_correlation() {
        let report = ErrorReport::new(ErrorKind::Protocol, "metadata encoding failed")
            .caused_by(ErrorReport::new(ErrorKind::Storage, "synthetic cause"))
            .with_correlation(uuid::Uuid::new_v4());
        for result in [
            Err(BrokerError::Channel(report.clone())),
            Ok(Reply::Error(BrokerError::Channel(report.clone()))),
        ] {
            let wire::Reply::Error(failure) = reply(result) else {
                panic!()
            };
            assert_eq!(failure.report, report);
        }
    }
}
