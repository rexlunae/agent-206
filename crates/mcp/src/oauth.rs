//! Vault-brokered OAuth 2.0 + PKCE (`INT-034`, `AUTH-060`).
//!
//! Implements:
//! - RFC 7636 PKCE with `S256` exclusively (`plain` is forbidden).
//! - RFC 9728 Protected Resource Metadata discovery & validation.
//! - RFC 8414 Authorization Server Metadata discovery & validation.
//! - Strict HTTPS + exact-origin + public-IP SSRF guards for all OAuth
//!   endpoints and resolved DNS addresses.
//! - One-time CSRF `state` + PKCE verifier binding.
//! - Vault-brokered token exchange & refresh plans: access and refresh tokens
//!   are redacted in `Debug`/`Display`, zeroized on drop, and stored/refreshed
//!   exclusively through the vault broker — never in gateway settings, env
//!   files, logs, or client storage.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fmt,
    net::{IpAddr, Ipv4Addr, SocketAddr},
};
use url::Url;
use zeroize::{Zeroize, ZeroizeOnDrop};

/// Maximum metadata or token JSON payload accepted from an OAuth server.
pub const MAX_OAUTH_METADATA_BYTES: usize = 64 << 10;

/// RFC 7636 minimum and maximum PKCE `code_verifier` lengths.
const PKCE_MIN_LEN: usize = 43;
const PKCE_MAX_LEN: usize = 128;

/// Why an OAuth 2.0 + PKCE step failed (`INT-034`).
///
/// Error messages never include secrets, authorization codes, verifiers,
/// state tokens, or full query strings.
#[derive(Debug, thiserror::Error)]
pub enum OAuthError {
    #[error("could not generate cryptographic randomness for OAuth")]
    Entropy,
    #[error("invalid PKCE code verifier (must be 43..=128 RFC 7636 unreserved characters)")]
    InvalidPkceVerifier,
    #[error("OAuth endpoint URL is malformed")]
    InvalidUrl(#[source] url::ParseError),
    #[error("OAuth endpoint must use HTTPS without credentials or a fragment")]
    InsecureEndpoint,
    #[error("OAuth endpoint host is missing, private, loopback, or otherwise non-public")]
    NonPublicEndpoint,
    #[error(
        "OAuth redirect URI must be HTTPS or an RFC 8252 loopback HTTP URI without credentials or fragment"
    )]
    InvalidRedirectUri,
    #[error("OAuth metadata exceeds the {limit}-byte safety limit")]
    MetadataTooLarge { limit: usize },
    #[error("OAuth metadata document is invalid JSON")]
    InvalidMetadata(#[source] serde_json::Error),
    #[error("protected resource metadata resource does not match the MCP server's exact origin")]
    ResourceOriginMismatch,
    #[error("protected resource metadata lists no valid authorization servers")]
    MissingAuthorizationServer,
    #[error("authorization server metadata issuer does not match the discovered issuer")]
    IssuerMismatch,
    #[error("authorization server does not advertise S256 PKCE support")]
    PkceS256Unsupported,
    #[error("OAuth callback state does not match the pending authorization")]
    StateMismatch,
    #[error("OAuth authorization code is empty or contains invalid characters")]
    InvalidAuthorizationCode,
    #[error("OAuth client_id is empty or contains invalid characters")]
    InvalidClientId,
    #[error("vault credential name for OAuth tokens is invalid")]
    InvalidCredentialName,
    #[error("OAuth token response is invalid or missing a Bearer access token")]
    InvalidTokenResponse,
}

/// Redacted, zeroized secret string used for PKCE verifiers, OAuth state,
/// authorization codes, and broker-only token payloads.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct OAuthSecret(String);

impl OAuthSecret {
    pub fn new(value: String) -> Self {
        Self(value)
    }

    /// Expose the secret value only at the broker boundary (never for logging
    /// or serialization into settings/state).
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for OAuthSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

impl fmt::Display for OAuthSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// PKCE code challenge method. Only `S256` is allowed (`INT-034`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PkceMethod {
    #[serde(rename = "S256")]
    S256,
}

impl PkceMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::S256 => "S256",
        }
    }
}

/// RFC 7636 PKCE verifier/challenge pair (`S256` only).
///
/// `Debug` and `Display` redact the verifier.
#[derive(Clone)]
pub struct PkceChallenge {
    verifier: OAuthSecret,
    challenge: String,
    method: PkceMethod,
}

impl fmt::Debug for PkceChallenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PkceChallenge")
            .field("verifier", &self.verifier)
            .field("challenge", &self.challenge)
            .field("method", &self.method)
            .finish()
    }
}

impl PkceChallenge {
    /// Generate a fresh 256-bit random PKCE verifier and its `S256` challenge.
    pub fn generate() -> Result<Self, OAuthError> {
        let mut raw = [0u8; 32];
        getrandom::fill(&mut raw).map_err(|_| OAuthError::Entropy)?;
        let verifier = URL_SAFE_NO_PAD.encode(raw);
        raw.zeroize();
        Self::from_verifier(verifier)
    }

    /// Build an `S256` PKCE challenge from a caller-supplied verifier (useful
    /// for deterministic RFC 7636 test vectors).
    pub fn from_verifier(verifier: String) -> Result<Self, OAuthError> {
        if !(PKCE_MIN_LEN..=PKCE_MAX_LEN).contains(&verifier.len())
            || !verifier.bytes().all(is_pkce_unreserved)
        {
            return Err(OAuthError::InvalidPkceVerifier);
        }
        let challenge = compute_s256_challenge(&verifier);
        Ok(Self {
            verifier: OAuthSecret::new(verifier),
            challenge,
            method: PkceMethod::S256,
        })
    }

    pub fn challenge(&self) -> &str {
        &self.challenge
    }

    pub fn method(&self) -> PkceMethod {
        self.method
    }

    pub fn verifier(&self) -> &OAuthSecret {
        &self.verifier
    }

    /// Verify that `verifier` hashes to `expected_challenge` under RFC 7636 `S256`.
    pub fn verify_s256(verifier: &str, expected_challenge: &str) -> bool {
        if !(PKCE_MIN_LEN..=PKCE_MAX_LEN).contains(&verifier.len())
            || !verifier.bytes().all(is_pkce_unreserved)
        {
            return false;
        }
        constant_time_eq(
            compute_s256_challenge(verifier).as_bytes(),
            expected_challenge.as_bytes(),
        )
    }
}

fn is_pkce_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
}

fn compute_s256_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn generate_state() -> Result<OAuthSecret, OAuthError> {
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).map_err(|_| OAuthError::Entropy)?;
    let encoded = URL_SAFE_NO_PAD.encode(raw);
    raw.zeroize();
    Ok(OAuthSecret::new(encoded))
}

/// Whether `address` is a globally routable public IP address (SSRF guard).
pub fn is_public_ip(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(addr) => is_public_v4(addr),
        IpAddr::V6(addr) => {
            if let Some(mapped) = addr.to_ipv4_mapped() {
                return is_public_v4(mapped);
            }
            let segments = addr.segments();
            // Global unicast (2000::/3), excluding Teredo (2001:0000::/32),
            // documentation (2001:db8::/32), and 6to4 (2002::/16).
            segments[0] & 0xe000 == 0x2000
                && !(segments[0] == 0x2001 && (segments[1] == 0 || segments[1] == 0x0db8))
                && segments[0] != 0x2002
        }
    }
}

fn is_public_v4(address: Ipv4Addr) -> bool {
    let [a, b, c, _] = address.octets();
    !(a == 0
        || a == 10
        || a == 127
        || a >= 224
        || (a == 100 && b & 0xc0 == 64)
        || (a == 169 && b == 254)
        || (a == 172 && b & 0xf0 == 16)
        || (a == 192 && ((b == 0 && (c == 0 || c == 2)) || b == 168 || (b == 88 && c == 99)))
        || (a == 198 && (b == 18 || b == 19 || (b == 51 && c == 100)))
        || (a == 203 && b == 0 && c == 113))
}

/// Validate a remote OAuth endpoint URL (metadata, issuer, authorization, token,
/// revocation): requires `https://`, no userinfo, no fragment, and rejects
/// loopback/private/link-local IPs and local hostnames (SSRF guard).
pub fn validate_oauth_endpoint(raw: &str) -> Result<Url, OAuthError> {
    let url = Url::parse(raw).map_err(OAuthError::InvalidUrl)?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(OAuthError::InsecureEndpoint);
    }
    match url.host() {
        None => return Err(OAuthError::NonPublicEndpoint),
        Some(url::Host::Ipv4(ip)) if !is_public_ip(IpAddr::V4(ip)) => {
            return Err(OAuthError::NonPublicEndpoint);
        }
        Some(url::Host::Ipv6(ip)) if !is_public_ip(IpAddr::V6(ip)) => {
            return Err(OAuthError::NonPublicEndpoint);
        }
        Some(url::Host::Domain(domain)) => {
            let lower = domain.trim_end_matches('.').to_ascii_lowercase();
            if lower.is_empty()
                || lower == "localhost"
                || lower.ends_with(".localhost")
                || lower.ends_with(".local")
                || lower.ends_with(".internal")
                || lower.ends_with(".arpa")
                || !lower.contains('.')
            {
                return Err(OAuthError::NonPublicEndpoint);
            }
        }
        Some(_) => {}
    }
    Ok(url)
}

/// Validate DNS-resolved socket addresses for an OAuth endpoint before
/// connecting (prevents DNS rebinding to private/metadata addresses).
pub fn validate_resolved_addrs(addrs: &[SocketAddr]) -> Result<(), OAuthError> {
    if addrs.is_empty() || !addrs.iter().all(|addr| is_public_ip(addr.ip())) {
        return Err(OAuthError::NonPublicEndpoint);
    }
    Ok(())
}

/// Validate an OAuth redirect URI: HTTPS or RFC 8252 native loopback HTTP
/// (`127.0.0.1` or `[::1]`), with no credentials or fragment.
pub fn validate_redirect_uri(raw: &str) -> Result<Url, OAuthError> {
    let url = Url::parse(raw).map_err(OAuthError::InvalidUrl)?;
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err(OAuthError::InvalidRedirectUri);
    }
    match url.scheme() {
        "https" => Ok(url),
        "http" => {
            let loopback = matches!(
                url.host(),
                Some(url::Host::Ipv4(Ipv4Addr::LOCALHOST))
                    | Some(url::Host::Ipv6(std::net::Ipv6Addr::LOCALHOST))
            );
            if loopback {
                Ok(url)
            } else {
                Err(OAuthError::InvalidRedirectUri)
            }
        }
        _ => Err(OAuthError::InvalidRedirectUri),
    }
}

/// Exact ASCII origin (`scheme://host[:port]`) used to bind vault credentials
/// to a single MCP server origin (`AUTH-060`).
pub fn exact_origin(url: &Url) -> Result<String, OAuthError> {
    if !matches!(url.scheme(), "https" | "http") || url.host().is_none() {
        return Err(OAuthError::InsecureEndpoint);
    }
    Ok(url.origin().ascii_serialization())
}

/// Build the RFC 9728 Protected Resource Metadata discovery URL for a remote
/// MCP resource server endpoint.
pub fn protected_resource_metadata_url(resource_url: &Url) -> Result<Url, OAuthError> {
    let validated = validate_oauth_endpoint(resource_url.as_str())?;
    let origin = exact_origin(&validated)?;
    let path = validated.path().trim_start_matches('/');
    let well_known = if path.is_empty() {
        format!("{origin}/.well-known/oauth-protected-resource")
    } else {
        format!("{origin}/.well-known/oauth-protected-resource/{path}")
    };
    Url::parse(&well_known).map_err(OAuthError::InvalidUrl)
}

/// Build the RFC 8414 Authorization Server Metadata discovery URL for `issuer`.
pub fn authorization_server_metadata_url(issuer: &Url) -> Result<Url, OAuthError> {
    let validated = validate_oauth_endpoint(issuer.as_str())?;
    let origin = exact_origin(&validated)?;
    let path = validated.path().trim_matches('/');
    let well_known = if path.is_empty() {
        format!("{origin}/.well-known/oauth-authorization-server")
    } else {
        format!("{origin}/.well-known/oauth-authorization-server/{path}")
    };
    Url::parse(&well_known).map_err(OAuthError::InvalidUrl)
}

/// Parsed `WWW-Authenticate: Bearer ...` challenge parameters from an HTTP 401
/// MCP response (RFC 9728).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BearerChallenge {
    pub resource_metadata: Option<String>,
    pub scope: Option<String>,
}

/// Extract `resource_metadata` and `scope` from a `WWW-Authenticate` header,
/// validating any `resource_metadata` URL against the HTTPS/SSRF guard.
pub fn parse_www_authenticate(header: &str) -> Result<Option<BearerChallenge>, OAuthError> {
    let trimmed = header.trim();
    let Some(rest) = trimmed
        .strip_prefix("Bearer ")
        .or_else(|| trimmed.strip_prefix("bearer "))
    else {
        return Ok(None);
    };
    let mut resource_metadata = None;
    let mut scope = None;
    for part in rest.split(',') {
        let part = part.trim();
        let Some((key, raw_val)) = part.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let val = raw_val.trim().trim_matches('"');
        match key.as_str() {
            "resource_metadata" if !val.is_empty() => {
                validate_oauth_endpoint(val)?;
                resource_metadata = Some(val.to_owned());
            }
            "scope" if !val.is_empty() => {
                scope = Some(val.to_owned());
            }
            _ => {}
        }
    }
    Ok(Some(BearerChallenge {
        resource_metadata,
        scope,
    }))
}

/// RFC 9728 Protected Resource Metadata document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtectedResourceMetadata {
    pub resource: String,
    #[serde(default)]
    pub authorization_servers: Vec<String>,
    #[serde(default)]
    pub scopes_supported: Vec<String>,
    #[serde(default)]
    pub bearer_methods_supported: Vec<String>,
}

/// Parse and validate RFC 9728 Protected Resource Metadata against the
/// expected MCP server URL (enforcing exact origin + SSRF validation on all
/// advertised authorization servers).
pub fn parse_protected_resource_metadata(
    bytes: &[u8],
    expected_resource: &Url,
) -> Result<ProtectedResourceMetadata, OAuthError> {
    if bytes.len() > MAX_OAUTH_METADATA_BYTES {
        return Err(OAuthError::MetadataTooLarge {
            limit: MAX_OAUTH_METADATA_BYTES,
        });
    }
    let expected = validate_oauth_endpoint(expected_resource.as_str())?;
    let meta: ProtectedResourceMetadata =
        serde_json::from_slice(bytes).map_err(OAuthError::InvalidMetadata)?;
    let advertised = validate_oauth_endpoint(&meta.resource)?;
    if exact_origin(&advertised)? != exact_origin(&expected)? {
        return Err(OAuthError::ResourceOriginMismatch);
    }
    if meta.authorization_servers.is_empty() {
        return Err(OAuthError::MissingAuthorizationServer);
    }
    for issuer in &meta.authorization_servers {
        validate_oauth_endpoint(issuer)?;
    }
    Ok(meta)
}

/// RFC 8414 Authorization Server Metadata document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorizationServerMetadata {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    #[serde(default)]
    pub revocation_endpoint: Option<String>,
    #[serde(default)]
    pub code_challenge_methods_supported: Vec<String>,
    #[serde(default)]
    pub grant_types_supported: Vec<String>,
    #[serde(default)]
    pub response_types_supported: Vec<String>,
    #[serde(default)]
    pub scopes_supported: Vec<String>,
}

/// Parse and validate RFC 8414 Authorization Server Metadata against
/// `expected_issuer`. Enforces exact issuer match (RFC 8414 §3.3), `S256` PKCE
/// support, and HTTPS + public-IP SSRF guards on every endpoint.
pub fn parse_authorization_server_metadata(
    bytes: &[u8],
    expected_issuer: &Url,
) -> Result<AuthorizationServerMetadata, OAuthError> {
    if bytes.len() > MAX_OAUTH_METADATA_BYTES {
        return Err(OAuthError::MetadataTooLarge {
            limit: MAX_OAUTH_METADATA_BYTES,
        });
    }
    let expected = validate_oauth_endpoint(expected_issuer.as_str())?;
    let meta: AuthorizationServerMetadata =
        serde_json::from_slice(bytes).map_err(OAuthError::InvalidMetadata)?;
    let advertised_issuer = validate_oauth_endpoint(&meta.issuer)?;
    if advertised_issuer.as_str().trim_end_matches('/') != expected.as_str().trim_end_matches('/') {
        return Err(OAuthError::IssuerMismatch);
    }
    if !meta
        .code_challenge_methods_supported
        .iter()
        .any(|m| m == "S256")
    {
        return Err(OAuthError::PkceS256Unsupported);
    }
    validate_oauth_endpoint(&meta.authorization_endpoint)?;
    validate_oauth_endpoint(&meta.token_endpoint)?;
    if let Some(revocation) = &meta.revocation_endpoint {
        validate_oauth_endpoint(revocation)?;
    }
    Ok(meta)
}

/// Non-secret vault binding persisted for an OAuth-authenticated MCP server.
///
/// Contains ONLY the opaque vault credential name and origin/endpoint metadata
/// — NEVER access tokens, refresh tokens, or client secrets (`INT-034`,
/// `AUTH-060`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultOAuthBinding {
    /// Name of the encrypted vault entry holding the access & refresh tokens.
    pub vault_credential: String,
    /// Exact ASCII origin of the MCP server to which the token is bound.
    pub resource_origin: String,
    /// Canonical MCP resource URL (RFC 8707 `resource` parameter).
    pub resource_url: String,
    /// Validated HTTPS OAuth issuer URL.
    pub issuer: String,
    /// Validated HTTPS token endpoint used by the vault broker for refreshes.
    pub token_endpoint: String,
    /// Public OAuth client identifier.
    pub client_id: String,
    /// Granted OAuth scopes.
    #[serde(default)]
    pub scopes: Vec<String>,
}

impl VaultOAuthBinding {
    pub fn validate(&self) -> Result<(), OAuthError> {
        validate_credential_name(&self.vault_credential)?;
        validate_client_id(&self.client_id)?;
        let resource = validate_oauth_endpoint(&self.resource_url)?;
        if exact_origin(&resource)? != self.resource_origin {
            return Err(OAuthError::ResourceOriginMismatch);
        }
        validate_oauth_endpoint(&self.issuer)?;
        validate_oauth_endpoint(&self.token_endpoint)?;
        Ok(())
    }
}

/// Parameters for starting an Authorization Code + PKCE (`S256`) flow.
#[derive(Debug, Clone)]
pub struct AuthorizationStart {
    pub resource_url: String,
    pub server_metadata: AuthorizationServerMetadata,
    pub client_id: String,
    pub redirect_uri: String,
    pub scopes: Vec<String>,
    pub vault_credential: String,
}

/// In-memory pending OAuth authorization binding CSRF `state` and PKCE
/// `code_verifier` to the exact resource origin and vault entry.
///
/// `Debug` redacts both `state` and `pkce.verifier`.
pub struct PendingAuthorization {
    state: OAuthSecret,
    pkce: PkceChallenge,
    authorization_endpoint: Url,
    redirect_uri: Url,
    binding: VaultOAuthBinding,
}

impl fmt::Debug for PendingAuthorization {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingAuthorization")
            .field("state", &self.state)
            .field("pkce", &self.pkce)
            .field("authorization_endpoint", &self.authorization_endpoint)
            .field("redirect_uri", &self.redirect_uri)
            .field("binding", &self.binding)
            .finish()
    }
}

impl PendingAuthorization {
    /// Start a new Authorization Code + PKCE (`S256`) flow after metadata
    /// discovery has succeeded.
    pub fn start(params: AuthorizationStart) -> Result<Self, OAuthError> {
        validate_credential_name(&params.vault_credential)?;
        validate_client_id(&params.client_id)?;
        let resource = validate_oauth_endpoint(&params.resource_url)?;
        let resource_origin = exact_origin(&resource)?;
        let authorization_endpoint =
            validate_oauth_endpoint(&params.server_metadata.authorization_endpoint)?;
        validate_oauth_endpoint(&params.server_metadata.token_endpoint)?;
        validate_oauth_endpoint(&params.server_metadata.issuer)?;
        if !params
            .server_metadata
            .code_challenge_methods_supported
            .iter()
            .any(|m| m == "S256")
        {
            return Err(OAuthError::PkceS256Unsupported);
        }
        let redirect_uri = validate_redirect_uri(&params.redirect_uri)?;
        let pkce = PkceChallenge::generate()?;
        let state = generate_state()?;
        Ok(Self {
            state,
            pkce,
            authorization_endpoint,
            redirect_uri,
            binding: VaultOAuthBinding {
                vault_credential: params.vault_credential,
                resource_origin,
                resource_url: resource.to_string(),
                issuer: params.server_metadata.issuer,
                token_endpoint: params.server_metadata.token_endpoint,
                client_id: params.client_id,
                scopes: params.scopes,
            },
        })
    }

    pub fn binding(&self) -> &VaultOAuthBinding {
        &self.binding
    }

    pub fn pkce_challenge(&self) -> &str {
        self.pkce.challenge()
    }

    /// Expose the CSRF state parameter only for building/testing the browser
    /// redirect handshake.
    pub fn state(&self) -> &OAuthSecret {
        &self.state
    }

    /// Build the user-agent authorization URL carrying `code_challenge`,
    /// `code_challenge_method=S256`, `state`, and RFC 8707 `resource`.
    pub fn authorization_url(&self) -> Url {
        let mut url = self.authorization_endpoint.clone();
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("response_type", "code");
            query.append_pair("client_id", &self.binding.client_id);
            query.append_pair("redirect_uri", self.redirect_uri.as_str());
            query.append_pair("code_challenge", self.pkce.challenge());
            query.append_pair("code_challenge_method", self.pkce.method().as_str());
            query.append_pair("state", self.state.expose());
            query.append_pair("resource", &self.binding.resource_url);
            if !self.binding.scopes.is_empty() {
                query.append_pair("scope", &self.binding.scopes.join(" "));
            }
        }
        url
    }

    /// Validate the browser redirect callback and consume this pending flow
    /// (preventing state/code replay), producing a broker-executed
    /// [`TokenExchangePlan`].
    pub fn complete_callback(
        self,
        callback_state: &str,
        authorization_code: &str,
    ) -> Result<TokenExchangePlan, OAuthError> {
        if !constant_time_eq(self.state.expose().as_bytes(), callback_state.as_bytes()) {
            return Err(OAuthError::StateMismatch);
        }
        if authorization_code.is_empty()
            || authorization_code.len() > 4096
            || authorization_code.chars().any(char::is_control)
        {
            return Err(OAuthError::InvalidAuthorizationCode);
        }
        Ok(TokenExchangePlan {
            binding: self.binding,
            redirect_uri: self.redirect_uri.to_string(),
            code: OAuthSecret::new(authorization_code.to_owned()),
            code_verifier: self.pkce.verifier,
        })
    }
}

/// Vault-brokered Authorization Code exchange plan (`INT-034`, `AUTH-060`).
///
/// The vault broker executes this POST against `binding.token_endpoint` and
/// stores the resulting access + refresh tokens directly inside the encrypted
/// vault under `binding.vault_credential` bound to `binding.resource_origin`.
/// `Debug` redacts both `code` and `code_verifier`.
pub struct TokenExchangePlan {
    pub binding: VaultOAuthBinding,
    pub redirect_uri: String,
    code: OAuthSecret,
    code_verifier: OAuthSecret,
}

impl fmt::Debug for TokenExchangePlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenExchangePlan")
            .field("binding", &self.binding)
            .field("redirect_uri", &self.redirect_uri)
            .field("code", &self.code)
            .field("code_verifier", &self.code_verifier)
            .finish()
    }
}

impl TokenExchangePlan {
    /// Form fields to be sent by the vault broker to `binding.token_endpoint`.
    pub fn broker_form_fields(&self) -> Vec<(&'static str, String)> {
        vec![
            ("grant_type", "authorization_code".to_owned()),
            ("code", self.code.expose().to_owned()),
            ("redirect_uri", self.redirect_uri.clone()),
            ("client_id", self.binding.client_id.clone()),
            ("code_verifier", self.code_verifier.expose().to_owned()),
            ("resource", self.binding.resource_url.clone()),
        ]
    }
}

/// Vault-brokered token refresh plan (`INT-034`, `AUTH-060`).
///
/// Holds ZERO secrets: the gateway sends this plan to the vault broker, which
/// loads the encrypted refresh token from `binding.vault_credential`, performs
/// the refresh POST to `binding.token_endpoint`, and rotates the stored vault
/// entry in place without ever returning token values to the gateway.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenRefreshPlan {
    pub binding: VaultOAuthBinding,
}

impl TokenRefreshPlan {
    pub fn new(binding: VaultOAuthBinding) -> Result<Self, OAuthError> {
        binding.validate()?;
        Ok(Self { binding })
    }

    /// Non-secret form parameters; the vault broker appends
    /// `("refresh_token", <vault secret>)` inside the broker process boundary.
    pub fn non_secret_form_fields(&self) -> Vec<(&'static str, String)> {
        let mut fields = vec![
            ("grant_type", "refresh_token".to_owned()),
            ("client_id", self.binding.client_id.clone()),
            ("resource", self.binding.resource_url.clone()),
        ];
        if !self.binding.scopes.is_empty() {
            fields.push(("scope", self.binding.scopes.join(" ")));
        }
        fields
    }
}

/// Broker-side parsed OAuth 2.0 token response.
///
/// Zeroized on drop, non-serializable to gateway config, and completely
/// redacted in `Debug` and `Display`.
pub struct OAuthTokenSet {
    access_token: OAuthSecret,
    refresh_token: Option<OAuthSecret>,
    pub expires_in: Option<u64>,
    pub scope: Option<String>,
}

impl fmt::Debug for OAuthTokenSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthTokenSet")
            .field("access_token", &self.access_token)
            .field("refresh_token", &self.refresh_token)
            .field("expires_in", &self.expires_in)
            .field("scope", &self.scope)
            .finish()
    }
}

impl fmt::Display for OAuthTokenSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OAuthTokenSet(<redacted>)")
    }
}

impl OAuthTokenSet {
    pub fn access_token(&self) -> &OAuthSecret {
        &self.access_token
    }

    pub fn refresh_token(&self) -> Option<&OAuthSecret> {
        self.refresh_token.as_ref()
    }
}

/// Parse an OAuth 2.0 token endpoint JSON response inside the vault broker.
pub fn parse_token_response(bytes: &[u8]) -> Result<OAuthTokenSet, OAuthError> {
    #[derive(Deserialize)]
    struct RawTokenResponse {
        access_token: String,
        token_type: String,
        #[serde(default)]
        refresh_token: Option<String>,
        #[serde(default)]
        expires_in: Option<u64>,
        #[serde(default)]
        scope: Option<String>,
    }
    if bytes.len() > MAX_OAUTH_METADATA_BYTES {
        return Err(OAuthError::MetadataTooLarge {
            limit: MAX_OAUTH_METADATA_BYTES,
        });
    }
    let raw: RawTokenResponse =
        serde_json::from_slice(bytes).map_err(|_| OAuthError::InvalidTokenResponse)?;
    if !raw.token_type.eq_ignore_ascii_case("bearer")
        || raw.access_token.is_empty()
        || raw.access_token.chars().any(char::is_control)
    {
        return Err(OAuthError::InvalidTokenResponse);
    }
    if let Some(refresh) = &raw.refresh_token
        && (refresh.is_empty() || refresh.chars().any(char::is_control))
    {
        return Err(OAuthError::InvalidTokenResponse);
    }
    Ok(OAuthTokenSet {
        access_token: OAuthSecret::new(raw.access_token),
        refresh_token: raw.refresh_token.map(OAuthSecret::new),
        expires_in: raw.expires_in,
        scope: raw.scope,
    })
}

fn validate_credential_name(name: &str) -> Result<(), OAuthError> {
    if !(1..=256).contains(&name.chars().count()) || name.chars().any(char::is_control) {
        return Err(OAuthError::InvalidCredentialName);
    }
    Ok(())
}

fn validate_client_id(client_id: &str) -> Result<(), OAuthError> {
    if client_id.is_empty() || client_id.len() > 512 || client_id.chars().any(char::is_control) {
        return Err(OAuthError::InvalidClientId);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv6Addr, SocketAddrV4};

    /// INT-034: RFC 7636 Appendix B S256 test vector & generated PKCE challenge verification.
    #[test]
    fn pkce_s256_matches_rfc7636_vector_and_verifies_generated_pairs() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let expected_challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        let pkce = PkceChallenge::from_verifier(verifier.to_owned()).unwrap();
        assert_eq!(pkce.method(), PkceMethod::S256);
        assert_eq!(pkce.challenge(), expected_challenge);
        assert!(PkceChallenge::verify_s256(verifier, expected_challenge));
        assert!(!PkceChallenge::verify_s256(verifier, "wrong-challenge"));

        let generated = PkceChallenge::generate().unwrap();
        assert!(PkceChallenge::verify_s256(
            generated.verifier().expose(),
            generated.challenge()
        ));
        // Short or illegal verifiers are rejected.
        assert!(matches!(
            PkceChallenge::from_verifier("too-short".into()),
            Err(OAuthError::InvalidPkceVerifier)
        ));
        assert!(matches!(
            PkceChallenge::from_verifier("a".repeat(43) + " "),
            Err(OAuthError::InvalidPkceVerifier)
        ));
    }

    /// INT-034: RFC 9728 + RFC 8414 metadata discovery validation enforces exact origin,
    /// issuer equality, and mandatory S256 PKCE support.
    #[test]
    fn metadata_discovery_validates_resource_origin_issuer_and_pkce() {
        let resource = Url::parse("https://mcp.example.com/v1/mcp").unwrap();
        assert_eq!(
            protected_resource_metadata_url(&resource).unwrap().as_str(),
            "https://mcp.example.com/.well-known/oauth-protected-resource/v1/mcp"
        );
        let issuer = Url::parse("https://auth.example.com/tenant").unwrap();
        assert_eq!(
            authorization_server_metadata_url(&issuer).unwrap().as_str(),
            "https://auth.example.com/.well-known/oauth-authorization-server/tenant"
        );

        let prm_json = serde_json::json!({
            "resource": "https://mcp.example.com/v1/mcp",
            "authorization_servers": ["https://auth.example.com/tenant"],
            "scopes_supported": ["mcp:tools"]
        });
        let prm =
            parse_protected_resource_metadata(&serde_json::to_vec(&prm_json).unwrap(), &resource)
                .unwrap();
        assert_eq!(
            prm.authorization_servers,
            ["https://auth.example.com/tenant"]
        );

        // Origin mismatch in protected resource metadata is rejected.
        let wrong_prm = serde_json::json!({
            "resource": "https://evil.example.com/v1/mcp",
            "authorization_servers": ["https://auth.example.com/tenant"]
        });
        assert!(matches!(
            parse_protected_resource_metadata(&serde_json::to_vec(&wrong_prm).unwrap(), &resource),
            Err(OAuthError::ResourceOriginMismatch)
        ));

        let asm_json = serde_json::json!({
            "issuer": "https://auth.example.com/tenant",
            "authorization_endpoint": "https://auth.example.com/authorize",
            "token_endpoint": "https://auth.example.com/token",
            "code_challenge_methods_supported": ["S256"]
        });
        let asm =
            parse_authorization_server_metadata(&serde_json::to_vec(&asm_json).unwrap(), &issuer)
                .unwrap();
        assert_eq!(asm.token_endpoint, "https://auth.example.com/token");

        // Issuer mismatch (mix-up attack) is rejected.
        let bad_issuer = serde_json::json!({
            "issuer": "https://other.example.com/tenant",
            "authorization_endpoint": "https://auth.example.com/authorize",
            "token_endpoint": "https://auth.example.com/token",
            "code_challenge_methods_supported": ["S256"]
        });
        assert!(matches!(
            parse_authorization_server_metadata(&serde_json::to_vec(&bad_issuer).unwrap(), &issuer),
            Err(OAuthError::IssuerMismatch)
        ));

        // Server advertising only `plain` PKCE is rejected.
        let plain_only = serde_json::json!({
            "issuer": "https://auth.example.com/tenant",
            "authorization_endpoint": "https://auth.example.com/authorize",
            "token_endpoint": "https://auth.example.com/token",
            "code_challenge_methods_supported": ["plain"]
        });
        assert!(matches!(
            parse_authorization_server_metadata(&serde_json::to_vec(&plain_only).unwrap(), &issuer),
            Err(OAuthError::PkceS256Unsupported)
        ));
    }

    /// INT-034: SSRF guard refuses non-HTTPS, loopback, RFC1918, cloud metadata, and private IPs.
    #[test]
    fn ssrf_guard_refuses_non_public_and_insecure_oauth_endpoints() {
        for bad in [
            "http://auth.example.com/token",
            "https://user:pass@auth.example.com/token",
            "https://auth.example.com/token#frag",
            "https://127.0.0.1/token",
            "https://[::1]/token",
            "https://169.254.169.254/latest/meta-data",
            "https://10.0.0.5/token",
            "https://172.16.0.1/token",
            "https://192.168.1.1/token",
            "https://100.64.0.1/token",
            "https://[::ffff:169.254.169.254]/token",
            "https://localhost/token",
            "https://api.localhost/token",
            "https://printer.local/token",
            "https://metadata.internal/token",
            "https://intranet/token",
        ] {
            assert!(
                validate_oauth_endpoint(bad).is_err(),
                "expected SSRF/TLS refusal for {bad}"
            );
        }
        assert!(validate_oauth_endpoint("https://auth.example.com/token").is_ok());

        assert!(validate_resolved_addrs(&[]).is_err());
        assert!(
            validate_resolved_addrs(&[SocketAddr::V4(SocketAddrV4::new(
                Ipv4Addr::new(169, 254, 169, 254),
                443
            ))])
            .is_err()
        );
        assert!(
            validate_resolved_addrs(&[SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 443)])
                .is_err()
        );
        assert!(
            validate_resolved_addrs(&[SocketAddr::V4(SocketAddrV4::new(
                Ipv4Addr::new(93, 184, 216, 34),
                443
            ))])
            .is_ok()
        );
    }

    /// INT-034: State/PKCE binding, refresh plan, and zero secret leakage in Debug/Display.
    #[test]
    fn oauth_flow_binds_state_pkce_and_never_leaks_secrets_in_debug_or_display() {
        let asm = AuthorizationServerMetadata {
            issuer: "https://auth.example.com".into(),
            authorization_endpoint: "https://auth.example.com/authorize".into(),
            token_endpoint: "https://auth.example.com/token".into(),
            revocation_endpoint: None,
            code_challenge_methods_supported: vec!["S256".into()],
            grant_types_supported: vec!["authorization_code".into(), "refresh_token".into()],
            response_types_supported: vec!["code".into()],
            scopes_supported: vec!["mcp:read".into()],
        };
        let pending = PendingAuthorization::start(AuthorizationStart {
            resource_url: "https://mcp.example.com/mcp".into(),
            server_metadata: asm,
            client_id: "a206-client".into(),
            redirect_uri: "http://127.0.0.1:41234/callback".into(),
            scopes: vec!["mcp:read".into()],
            vault_credential: "mcp-oauth-entry".into(),
        })
        .unwrap();

        let state_secret = pending.state().expose().to_owned();
        let verifier_secret = pending.pkce.verifier().expose().to_owned();
        let pending_debug = format!("{pending:?}");
        assert!(!pending_debug.contains(&state_secret), "{pending_debug}");
        assert!(!pending_debug.contains(&verifier_secret), "{pending_debug}");

        let auth_url = pending.authorization_url();
        let pairs: std::collections::BTreeMap<_, _> = auth_url.query_pairs().into_owned().collect();
        assert_eq!(pairs.get("response_type").map(String::as_str), Some("code"));
        assert_eq!(
            pairs.get("code_challenge_method").map(String::as_str),
            Some("S256")
        );
        assert_eq!(
            pairs.get("resource").map(String::as_str),
            Some("https://mcp.example.com/mcp")
        );

        let code_secret = format!("code-{}", uuid::Uuid::new_v4().simple());
        let plan = pending
            .complete_callback(&state_secret, &code_secret)
            .unwrap();
        let plan_debug = format!("{plan:?}");
        assert!(!plan_debug.contains(&code_secret), "{plan_debug}");
        assert!(!plan_debug.contains(&verifier_secret), "{plan_debug}");
        assert_eq!(plan.binding.resource_origin, "https://mcp.example.com");

        let access_secret = format!("at-{}", uuid::Uuid::new_v4().simple());
        let refresh_secret = format!("rt-{}", uuid::Uuid::new_v4().simple());
        let token_json = serde_json::json!({
            "access_token": access_secret,
            "refresh_token": refresh_secret,
            "token_type": "Bearer",
            "expires_in": 3600,
            "scope": "mcp:read"
        });
        let tokens = parse_token_response(&serde_json::to_vec(&token_json).unwrap()).unwrap();
        let tokens_debug = format!("{tokens:?}");
        let tokens_display = format!("{tokens}");
        assert!(!tokens_debug.contains(&access_secret), "{tokens_debug}");
        assert!(!tokens_debug.contains(&refresh_secret), "{tokens_debug}");
        assert!(!tokens_display.contains(&access_secret), "{tokens_display}");
        assert!(
            !tokens_display.contains(&refresh_secret),
            "{tokens_display}"
        );

        // Refresh plan contains zero secrets and targets the exact validated binding.
        let refresh_plan = TokenRefreshPlan::new(plan.binding.clone()).unwrap();
        let fields = refresh_plan.non_secret_form_fields();
        assert!(
            fields
                .iter()
                .any(|(k, v)| *k == "grant_type" && v == "refresh_token")
        );
        assert!(!fields.iter().any(|(k, _)| *k == "refresh_token"));
    }

    /// INT-034: Mismatched callback state is refused (CSRF protection).
    #[test]
    fn mismatched_callback_state_is_rejected() {
        let asm = AuthorizationServerMetadata {
            issuer: "https://auth.example.com".into(),
            authorization_endpoint: "https://auth.example.com/authorize".into(),
            token_endpoint: "https://auth.example.com/token".into(),
            revocation_endpoint: None,
            code_challenge_methods_supported: vec!["S256".into()],
            grant_types_supported: vec![],
            response_types_supported: vec![],
            scopes_supported: vec![],
        };
        let pending = PendingAuthorization::start(AuthorizationStart {
            resource_url: "https://mcp.example.com/mcp".into(),
            server_metadata: asm,
            client_id: "a206-client".into(),
            redirect_uri: "http://127.0.0.1:41234/callback".into(),
            scopes: vec![],
            vault_credential: "mcp-oauth-entry".into(),
        })
        .unwrap();
        assert!(matches!(
            pending.complete_callback("wrong-state", "code-123"),
            Err(OAuthError::StateMismatch)
        ));
    }
}
