//! Security configuration, request guards, and API-catalog model resolution.
//!
//! Every request to the Antigravity compatibility router passes through
//! [`verify_request`], which enforces:
//! 1. Sealed-environment refusal (`ENV-007`) via [`CompatBackend::is_sealed_environment`].
//! 2. Exact `Host` allowlisting to prevent DNS rebinding.
//! 3. Strict `Origin` validation rejecting cross-origin browser requests.
//! 4. Constant-time CSRF / bearer authentication on loopback, or TOTP/broker
//!    session authentication over HTTPS on non-loopback listeners.
//! 5. Required `Content-Type` headers on `POST` endpoints.

use crate::{
    backend::{CatalogModel, CompatBackend},
    envelope::DEFAULT_MAX_FRAME_LEN,
    error::{CompatError, ConnectCode},
};
use a206_core::ModelKey;
use axum::http::{HeaderMap, HeaderName, Method, Uri, Version, header};
use std::{fmt, net::SocketAddr};
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, ZeroizeOnDrop};

/// CSRF header used by `exa.language_server_pb.LanguageServerService` clients.
pub const CODEIUM_CSRF_HEADER: HeaderName = HeaderName::from_static("x-codeium-csrf-token");

/// CSRF header used by `product.v1.ConversationService` clients.
pub const ANTIGRAVITY_CSRF_HEADER: HeaderName = HeaderName::from_static("x-antigravity-csrf-token");

/// Connect protocol request deadline header (`Connect-Timeout-Ms`).
pub const CONNECT_TIMEOUT_HEADER: HeaderName = HeaderName::from_static("connect-timeout-ms");

/// Path of the Connect server-streaming `GetSidecarLogs` endpoint.
pub const SIDECAR_LOGS_PATH: &str = "/exa.language_server_pb.LanguageServerService/GetSidecarLogs";

/// Redacted, zeroizing secret token wrapper for loopback CSRF/bearer auth.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct SecretToken(String);

impl SecretToken {
    /// Creates a new secret token wrapper.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Returns `true` if the token is empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Constant-time comparison against a candidate token string.
    pub fn matches(&self, candidate: &str) -> bool {
        constant_time_eq(self.0.as_bytes(), candidate.as_bytes())
    }
}

impl fmt::Debug for SecretToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretToken(<redacted>)")
    }
}

/// Constant-time byte-slice comparison backed by [`subtle::ConstantTimeEq`].
pub fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    bool::from(left.ct_eq(right))
}

/// Startup validation errors for [`CompatConfig`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SecurityConfigError {
    #[error("loopback mode requires a loopback listen address, got {addr}")]
    NonLoopbackAddress { addr: SocketAddr },

    #[error("refusing non-loopback plain HTTP listener on {addr}; HTTPS (TLS) is required")]
    NonLoopbackPlainHttp { addr: SocketAddr },

    #[error(
        "remote non-loopback listener on {addr} must require TOTP/vault-broker session authentication"
    )]
    RemoteSessionAuthRequired { addr: SocketAddr },

    #[error("at least one allowed Host header value must be configured")]
    EmptyAllowedHosts,

    #[error("loopback CSRF/bearer token must not be empty")]
    EmptyCsrfToken,

    #[error("frame and body size limits must be non-zero")]
    ZeroSizeLimit,
}

/// Loopback-only listener configuration (`127.0.0.1` / `::1`).
#[derive(Debug, Clone)]
pub struct LoopbackConfig {
    pub listen_addr: SocketAddr,
    pub allowed_hosts: Vec<String>,
    pub allowed_origins: Vec<String>,
    pub csrf_token: SecretToken,
}

/// Non-loopback listener configuration; requires HTTPS and broker-verified sessions.
#[derive(Debug, Clone)]
pub struct RemoteConfig {
    pub listen_addr: SocketAddr,
    pub tls_enabled: bool,
    pub allowed_hosts: Vec<String>,
    pub require_broker_session: bool,
}

/// Network exposure policy for the compatibility listener.
#[derive(Debug, Clone)]
pub enum ExposureMode {
    Loopback(LoopbackConfig),
    Remote(RemoteConfig),
}

/// Top-level security and framing configuration for the compatibility router.
#[derive(Debug, Clone)]
pub struct CompatConfig {
    pub exposure: ExposureMode,
    pub max_body_bytes: usize,
    pub max_frame_bytes: usize,
}

impl CompatConfig {
    /// Constructs and validates a loopback configuration for `listen_addr`.
    pub fn loopback(
        listen_addr: SocketAddr,
        csrf_token: impl Into<String>,
    ) -> Result<Self, SecurityConfigError> {
        let port = listen_addr.port();
        let ip_host = match listen_addr.ip() {
            std::net::IpAddr::V4(v4) => format!("{v4}:{port}"),
            std::net::IpAddr::V6(v6) => format!("[{v6}]:{port}"),
        };
        let localhost = format!("localhost:{port}");
        let allowed_hosts = vec![ip_host.clone(), localhost.clone()];
        let allowed_origins = vec![format!("http://{ip_host}"), format!("http://{localhost}")];
        let config = Self {
            exposure: ExposureMode::Loopback(LoopbackConfig {
                listen_addr,
                allowed_hosts,
                allowed_origins,
                csrf_token: SecretToken::new(csrf_token),
            }),
            max_body_bytes: DEFAULT_MAX_FRAME_LEN,
            max_frame_bytes: DEFAULT_MAX_FRAME_LEN,
        };
        config.validate()?;
        Ok(config)
    }

    /// Constructs and validates a remote (non-loopback) configuration.
    ///
    /// Refuses plain HTTP (`tls_enabled == false`) and unauthenticated remote
    /// exposure (`require_broker_session == false`) immediately at startup.
    pub fn remote(
        listen_addr: SocketAddr,
        tls_enabled: bool,
        allowed_hosts: Vec<String>,
        require_broker_session: bool,
    ) -> Result<Self, SecurityConfigError> {
        let config = Self {
            exposure: ExposureMode::Remote(RemoteConfig {
                listen_addr,
                tls_enabled,
                allowed_hosts,
                require_broker_session,
            }),
            max_body_bytes: DEFAULT_MAX_FRAME_LEN,
            max_frame_bytes: DEFAULT_MAX_FRAME_LEN,
        };
        config.validate()?;
        Ok(config)
    }

    /// Overrides the maximum per-frame envelope payload size in bytes.
    pub fn with_max_frame_bytes(
        mut self,
        max_frame_bytes: usize,
    ) -> Result<Self, SecurityConfigError> {
        self.max_frame_bytes = max_frame_bytes;
        self.validate()?;
        Ok(self)
    }

    /// Overrides the maximum HTTP request body size in bytes.
    pub fn with_max_body_bytes(
        mut self,
        max_body_bytes: usize,
    ) -> Result<Self, SecurityConfigError> {
        self.max_body_bytes = max_body_bytes;
        self.validate()?;
        Ok(self)
    }

    /// Validates all security invariants before a router or listener can start.
    pub fn validate(&self) -> Result<(), SecurityConfigError> {
        if self.max_body_bytes == 0 || self.max_frame_bytes == 0 {
            return Err(SecurityConfigError::ZeroSizeLimit);
        }
        match &self.exposure {
            ExposureMode::Loopback(loopback) => {
                if !loopback.listen_addr.ip().is_loopback() {
                    return Err(SecurityConfigError::NonLoopbackAddress {
                        addr: loopback.listen_addr,
                    });
                }
                if loopback.allowed_hosts.is_empty()
                    || loopback.allowed_hosts.iter().any(|h| h.trim().is_empty())
                {
                    return Err(SecurityConfigError::EmptyAllowedHosts);
                }
                if loopback.csrf_token.is_empty() {
                    return Err(SecurityConfigError::EmptyCsrfToken);
                }
            }
            ExposureMode::Remote(remote) => {
                if !remote.tls_enabled {
                    return Err(SecurityConfigError::NonLoopbackPlainHttp {
                        addr: remote.listen_addr,
                    });
                }
                if !remote.require_broker_session {
                    return Err(SecurityConfigError::RemoteSessionAuthRequired {
                        addr: remote.listen_addr,
                    });
                }
                if remote.allowed_hosts.is_empty()
                    || remote.allowed_hosts.iter().any(|h| h.trim().is_empty())
                {
                    return Err(SecurityConfigError::EmptyAllowedHosts);
                }
            }
        }
        Ok(())
    }
}

/// Validates every incoming request against Agent 206's security boundaries.
pub async fn verify_request(
    config: &CompatConfig,
    backend: &dyn CompatBackend,
    method: &Method,
    uri: &Uri,
    version: Version,
    headers: &HeaderMap,
) -> Result<(), CompatError> {
    // 1. Sealed-environment refusal (ENV-007) runs before everything else.
    if backend.is_sealed_environment().await {
        return Err(CompatError::SealedEnvironment);
    }

    // 2. Exact Host / HTTP/2 :authority validation (anti-DNS-rebinding).
    // Never consult forwarded headers (X-Forwarded-Host, Forwarded).
    let host = resolve_effective_host(version, uri, headers)?;
    let allowed_hosts = match &config.exposure {
        ExposureMode::Loopback(loopback) => &loopback.allowed_hosts,
        ExposureMode::Remote(remote) => &remote.allowed_hosts,
    };
    if !allowed_hosts.iter().any(|allowed| allowed == host) {
        return Err(CompatError::HostNotAllowed);
    }

    // 3. Cross-origin Origin header validation.
    if headers.contains_key(header::ORIGIN) {
        let origin = header_str(headers, &header::ORIGIN).ok_or(CompatError::OriginNotAllowed)?;
        let origin_ok = match &config.exposure {
            ExposureMode::Loopback(loopback) => loopback
                .allowed_origins
                .iter()
                .any(|allowed| allowed == origin),
            ExposureMode::Remote(_) => origin
                .strip_prefix("https://")
                .is_some_and(|origin_host| origin_host == host),
        };
        if !origin_ok {
            return Err(CompatError::OriginNotAllowed);
        }
    }

    // 4. Authentication check (constant-time on loopback; broker session on remote).
    verify_auth(&config.exposure, backend, headers).await?;

    // 5. Required Content-Type validation on POST requests.
    if *method == Method::POST {
        let media_type = header_str(headers, &header::CONTENT_TYPE)
            .and_then(|value| value.split(';').next())
            .map(|value| value.trim().to_ascii_lowercase())
            .ok_or(CompatError::UnsupportedMediaType)?;

        let expected = if uri.path() == SIDECAR_LOGS_PATH {
            "application/connect+json"
        } else {
            "application/json"
        };
        if media_type != expected {
            return Err(CompatError::UnsupportedMediaType);
        }
    }

    Ok(())
}

/// Resolves the effective request host from `Host` and (for HTTP/2 and HTTP/3)
/// the URI `:authority` pseudo-header, rejecting duplicate `Host` headers,
/// embedded userinfo, or conflicting `Host` and `:authority` values.
fn resolve_effective_host<'a>(
    version: Version,
    uri: &'a Uri,
    headers: &'a HeaderMap,
) -> Result<&'a str, CompatError> {
    let mut host_values = headers.get_all(header::HOST).iter();
    let host_header = match (host_values.next(), host_values.next()) {
        (None, _) => None,
        (Some(_), Some(_)) => return Err(CompatError::HostNotAllowed),
        (Some(value), None) => {
            let text = value.to_str().map_err(|_| CompatError::HostNotAllowed)?;
            if text.is_empty() {
                return Err(CompatError::HostNotAllowed);
            }
            Some(text)
        }
    };

    let uri_authority = match uri.authority() {
        None => None,
        Some(authority) => {
            let text = authority.as_str();
            if text.is_empty() || text.contains('@') {
                return Err(CompatError::HostNotAllowed);
            }
            Some(text)
        }
    };

    match (host_header, uri_authority) {
        (Some(host), Some(authority)) => {
            if host != authority {
                return Err(CompatError::HostNotAllowed);
            }
            Ok(host)
        }
        (Some(host), None) => Ok(host),
        (None, Some(authority)) if matches!(version, Version::HTTP_2 | Version::HTTP_3) => {
            Ok(authority)
        }
        (None, _) => Err(CompatError::HostNotAllowed),
    }
}

/// Parses and validates the Connect protocol `Connect-Timeout-Ms` header.
///
/// Per the Connect specification, the value must be a single ASCII base-10
/// integer of at most 10 digits (`0..=9_999_999_999`).
pub fn parse_connect_timeout(headers: &HeaderMap) -> Result<Option<u64>, CompatError> {
    let mut values = headers.get_all(&CONNECT_TIMEOUT_HEADER).iter();
    let Some(first) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(CompatError::InvalidRequest {
            reason: "duplicate Connect-Timeout-Ms header".to_owned(),
        });
    }
    let raw = first
        .to_str()
        .map_err(|_| CompatError::InvalidRequest {
            reason: "Connect-Timeout-Ms must be valid ASCII digits".to_owned(),
        })?
        .trim();
    if !(1..=10).contains(&raw.len()) || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(CompatError::InvalidRequest {
            reason:
                "Connect-Timeout-Ms must be a non-negative base-10 integer of at most 10 digits"
                    .to_owned(),
        });
    }
    let ms = raw
        .parse::<u64>()
        .map_err(|_| CompatError::InvalidRequest {
            reason: "Connect-Timeout-Ms value is out of range".to_owned(),
        })?;
    Ok(Some(ms))
}

async fn verify_auth(
    exposure: &ExposureMode,
    backend: &dyn CompatBackend,
    headers: &HeaderMap,
) -> Result<(), CompatError> {
    let bearer = extract_bearer(headers)?;
    let codeium_csrf = extract_optional_header(headers, &CODEIUM_CSRF_HEADER)?;
    let antigravity_csrf = extract_optional_header(headers, &ANTIGRAVITY_CSRF_HEADER)?;

    match exposure {
        ExposureMode::Loopback(loopback) => {
            let mut presented = 0usize;
            for candidate in [bearer, codeium_csrf, antigravity_csrf]
                .into_iter()
                .flatten()
            {
                presented += 1;
                if !loopback.csrf_token.matches(candidate) {
                    return Err(CompatError::Unauthenticated);
                }
            }
            if presented == 0 {
                return Err(CompatError::Unauthenticated);
            }
            Ok(())
        }
        ExposureMode::Remote(_) => {
            // Remote HTTPS exposure requires a TOTP/broker-authenticated bearer
            // session; static CSRF tokens alone are never sufficient off loopback.
            let token = bearer.ok_or(CompatError::Unauthenticated)?;
            let valid = backend
                .verify_remote_session(token)
                .await
                .map_err(CompatError::Backend)?;
            if !valid {
                return Err(CompatError::Unauthenticated);
            }
            Ok(())
        }
    }
}

fn header_str<'a>(headers: &'a HeaderMap, name: &HeaderName) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn extract_optional_header<'a>(
    headers: &'a HeaderMap,
    name: &HeaderName,
) -> Result<Option<&'a str>, CompatError> {
    match headers.get(name) {
        None => Ok(None),
        Some(value) => {
            let text = value.to_str().map_err(|_| CompatError::Unauthenticated)?;
            if text.is_empty() {
                return Err(CompatError::Unauthenticated);
            }
            Ok(Some(text))
        }
    }
}

fn extract_bearer(headers: &HeaderMap) -> Result<Option<&str>, CompatError> {
    match headers.get(header::AUTHORIZATION) {
        None => Ok(None),
        Some(value) => {
            let text = value.to_str().map_err(|_| CompatError::Unauthenticated)?;
            let token = text
                .split_once(' ')
                .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("Bearer"))
                .map(|(_, token)| token.trim_start_matches(' '))
                .filter(|token| !token.is_empty())
                .ok_or(CompatError::Unauthenticated)?;
            Ok(Some(token))
        }
    }
}

/// Failures when resolving a requested `model_alias` against the live API catalog.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ModelResolutionError {
    #[error("model_alias must not be empty")]
    EmptyAlias,

    #[error("model alias {requested:?} was not found in the live API model catalog")]
    NotFound { requested: String },

    #[error("model alias {requested:?} matches multiple models in the live API catalog")]
    Ambiguous { requested: String },
}

impl ModelResolutionError {
    /// Maps model resolution errors to Connect error codes.
    pub const fn connect_code(&self) -> ConnectCode {
        match self {
            Self::EmptyAlias | Self::Ambiguous { .. } => ConnectCode::InvalidArgument,
            Self::NotFound { .. } => ConnectCode::NotFound,
        }
    }
}

/// Resolves a caller-supplied `model_alias` strictly against the live API catalog
/// returned by [`CompatBackend::list_models`].
///
/// Never consults hardcoded model names or silently falls back to another model.
pub fn resolve_model_alias(
    requested: &str,
    catalog: &[CatalogModel],
) -> Result<ModelKey, ModelResolutionError> {
    let trimmed = requested.trim();
    if trimmed.is_empty() {
        return Err(ModelResolutionError::EmptyAlias);
    }

    // 1. Exact model ID or `<provider_uuid>/<model_id>` match.
    let exact_id_matches: Vec<&CatalogModel> = catalog
        .iter()
        .filter(|entry| {
            entry.key.model == trimmed
                || format!("{}/{}", entry.key.provider, entry.key.model) == trimmed
        })
        .collect();
    if exact_id_matches.len() == 1 {
        return Ok(exact_id_matches[0].key.clone());
    }
    if exact_id_matches.len() > 1 {
        return Err(ModelResolutionError::Ambiguous {
            requested: trimmed.to_owned(),
        });
    }

    // 2. Case-insensitive match on live catalog aliases.
    let alias_matches: Vec<&CatalogModel> = catalog
        .iter()
        .filter(|entry| {
            entry
                .aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(trimmed))
        })
        .collect();
    if alias_matches.len() == 1 {
        return Ok(alias_matches[0].key.clone());
    }
    if alias_matches.len() > 1 {
        return Err(ModelResolutionError::Ambiguous {
            requested: trimmed.to_owned(),
        });
    }

    // 3. Case-insensitive match on live catalog display names.
    let display_matches: Vec<&CatalogModel> = catalog
        .iter()
        .filter(|entry| entry.display_name.eq_ignore_ascii_case(trimmed))
        .collect();
    if display_matches.len() == 1 {
        return Ok(display_matches[0].key.clone());
    }
    if display_matches.len() > 1 {
        return Err(ModelResolutionError::Ambiguous {
            requested: trimmed.to_owned(),
        });
    }

    Err(ModelResolutionError::NotFound {
        requested: trimmed.to_owned(),
    })
}
