//! Sandboxed SEP-1865 MCP Apps Host Contract (`INT-035`).
//!
//! MCP Apps (`ui://` resources with MIME type `text/html;profile=mcp-app`) are
//! untrusted server-supplied HTML/JS/CSS documents. They MUST render only
//! inside a unique-origin, CSP-sandboxed iframe or isolated webview with a
//! narrow, validated `postMessage` JSON-RPC bridge:
//! - `sandbox="allow-scripts"` (NEVER `allow-same-origin` with privileged
//!   chrome, NEVER `allow-top-navigation`, NEVER `allow-popups` unless both
//!   declared and permitted by host policy).
//! - Strict `Content-Security-Policy` derived solely from validated `_meta.ui`
//!   declarations (`default-src 'none'; script-src 'unsafe-inline';
//!   style-src 'unsafe-inline'; connect-src ...; img-src ...;
//!   frame-ancestors 'none'`).
//! - Narrow `postMessage` JSON-RPC allowlist: `ui/initialize`,
//!   `ui/notifications/size-changed`, and `tools/call` (always routed through
//!   gateway policy with [`Approval::NotRequested`]). An MCP App can NEVER
//!   approve itself, read vault secrets, or mutate host chrome.
use crate::{Approval, oauth::validate_oauth_endpoint};
use serde::{Deserialize, Serialize};
use url::Url;

/// URI scheme required for SEP-1865 MCP App UI resources.
pub const MCP_APP_URI_SCHEME: &str = "ui";

/// Required media type for SEP-1865 MCP App HTML documents.
pub const MCP_APP_MIME_TYPE: &str = "text/html;profile=mcp-app";

/// Maximum HTML document size accepted for one MCP App resource (2 MiB).
pub const MAX_APP_HTML_BYTES: usize = 2 << 20;

/// Maximum origins permitted in any single `_meta.ui.csp` origin list.
pub const MAX_CSP_ORIGINS: usize = 16;

/// Maximum size of one inbound `postMessage` JSON-RPC bridge message (256 KiB).
pub const MAX_BRIDGE_MESSAGE_BYTES: usize = 256 << 10;

/// Why an MCP App declaration, sandbox boundary, or bridge message was rejected
/// (`INT-035`).
#[derive(Debug, thiserror::Error)]
pub enum McpAppError {
    #[error("MCP App resource URI must use the ui:// scheme, found {scheme:?}")]
    InvalidScheme { scheme: String },
    #[error("MCP App resource URI is malformed or contains forbidden components")]
    InvalidUri,
    #[error("MCP App resource MIME type must be text/html;profile=mcp-app, found {found:?}")]
    InvalidMimeType { found: Option<String> },
    #[error("MCP App resource must be text HTML content, not a binary blob")]
    BinaryContentUnsupported,
    #[error("MCP App HTML document exceeds the {limit}-byte limit ({size} bytes)")]
    HtmlTooLarge { size: usize, limit: usize },
    #[error("MCP App _meta.ui metadata is malformed")]
    InvalidMetadata,
    #[error("MCP App CSP origin for {directive} is invalid or unsafe: {value:?}")]
    InvalidCspOrigin {
        directive: &'static str,
        value: String,
    },
    #[error("MCP App declared more than {limit} origins for {directive}")]
    TooManyCspOrigins {
        directive: &'static str,
        limit: usize,
    },
    #[error("MCP App sandbox attribute includes forbidden privilege flag {flag:?}")]
    ForbiddenSandboxFlag { flag: String },
    #[error("MCP App bridge message exceeds the {limit}-byte limit ({size} bytes)")]
    BridgePayloadTooLarge { size: usize, limit: usize },
    #[error("MCP App bridge message is not valid JSON-RPC 2.0")]
    BridgeMalformedJson(#[source] serde_json::Error),
    #[error("MCP App bridge message is missing required JSON-RPC 2.0 fields")]
    BridgeInvalidEnvelope,
    #[error("MCP App attempted forbidden privilege escalation via bridge method {method:?}")]
    BridgePrivilegeEscalation { method: String },
    #[error("MCP App bridge method {method:?} is not in the host allowlist")]
    BridgeMethodForbidden { method: String },
    #[error("MCP App size notification dimensions are invalid or out of bounds")]
    InvalidSizeNotification,
}

/// A validated `ui://` resource URI for a SEP-1865 MCP App.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpAppUri(String);

impl McpAppUri {
    pub fn parse(raw: &str) -> Result<Self, McpAppError> {
        if raw.is_empty() || raw.len() > 2048 || raw.chars().any(char::is_control) {
            return Err(McpAppError::InvalidUri);
        }
        let parsed = Url::parse(raw).map_err(|_| McpAppError::InvalidUri)?;
        if parsed.scheme() != MCP_APP_URI_SCHEME {
            return Err(McpAppError::InvalidScheme {
                scheme: parsed.scheme().to_owned(),
            });
        }
        if !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.host_str().is_none_or(str::is_empty)
        {
            return Err(McpAppError::InvalidUri);
        }
        if parsed
            .path_segments()
            .is_some_and(|mut segs| segs.any(|s| s == ".."))
        {
            return Err(McpAppError::InvalidUri);
        }
        Ok(Self(parsed.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Validate that a resource declares the SEP-1865 `text/html;profile=mcp-app`
/// MIME type.
pub fn validate_app_mime_type(mime: Option<&str>) -> Result<(), McpAppError> {
    let Some(raw) = mime else {
        return Err(McpAppError::InvalidMimeType { found: None });
    };
    let mut parts = raw.split(';').map(str::trim);
    let media = parts.next().unwrap_or_default();
    if !media.eq_ignore_ascii_case("text/html") {
        return Err(McpAppError::InvalidMimeType {
            found: Some(raw.to_owned()),
        });
    }
    let has_profile = parts.any(|param| {
        param.split_once('=').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case("profile")
                && v.trim().trim_matches('"').eq_ignore_ascii_case("mcp-app")
        })
    });
    if !has_profile {
        return Err(McpAppError::InvalidMimeType {
            found: Some(raw.to_owned()),
        });
    }
    Ok(())
}

/// Validated CSP origin declarations from `_meta.ui.csp` (SEP-1865).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpAppCspMeta {
    /// Allowed origins for `connect-src`.
    pub connect_domains: Vec<String>,
    /// Allowed origins for `img-src`, `font-src`, and `media-src`.
    pub resource_domains: Vec<String>,
    /// Allowed origins for nested `frame-src`.
    pub frame_domains: Vec<String>,
}

/// Validated `_meta.ui` declaration for a SEP-1865 MCP App resource.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpAppUiMeta {
    pub csp: McpAppCspMeta,
    /// Optional declared domain hint (informational only; NEVER grants
    /// `allow-same-origin` with host chrome).
    pub domain: Option<String>,
    pub prefers_border: Option<bool>,
    /// Whether the resource requests popup windows. Still denied unless the
    /// host policy also explicitly enables declared popups.
    pub allow_popups: bool,
}

/// Parse and validate `_meta.ui` from an MCP resource's `_meta` map.
pub fn parse_ui_meta(
    meta: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Result<McpAppUiMeta, McpAppError> {
    let Some(meta) = meta else {
        return Ok(McpAppUiMeta::default());
    };
    let Some(ui_val) = meta.get("ui") else {
        return Ok(McpAppUiMeta::default());
    };
    let Some(ui) = ui_val.as_object() else {
        return Err(McpAppError::InvalidMetadata);
    };

    let mut csp = McpAppCspMeta::default();
    if let Some(csp_val) = ui.get("csp") {
        let Some(csp_obj) = csp_val.as_object() else {
            return Err(McpAppError::InvalidMetadata);
        };
        csp.connect_domains = parse_origin_list(csp_obj.get("connectDomains"), "connect-src")?;
        csp.resource_domains = parse_origin_list(csp_obj.get("resourceDomains"), "img-src")?;
        csp.frame_domains = parse_origin_list(csp_obj.get("frameDomains"), "frame-src")?;
    }

    let domain = match ui.get("domain") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty()
                || trimmed.len() > 253
                || !trimmed
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
            {
                return Err(McpAppError::InvalidMetadata);
            }
            Some(trimmed.to_ascii_lowercase())
        }
        Some(_) => return Err(McpAppError::InvalidMetadata),
    };

    let prefers_border = match ui.get("prefersBorder") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::Bool(b)) => Some(*b),
        Some(_) => return Err(McpAppError::InvalidMetadata),
    };

    let allow_popups = match ui.get("allowPopups") {
        None | Some(serde_json::Value::Null) => false,
        Some(serde_json::Value::Bool(b)) => *b,
        Some(_) => return Err(McpAppError::InvalidMetadata),
    };

    Ok(McpAppUiMeta {
        csp,
        domain,
        prefers_border,
        allow_popups,
    })
}

fn parse_origin_list(
    value: Option<&serde_json::Value>,
    directive: &'static str,
) -> Result<Vec<String>, McpAppError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let Some(array) = value.as_array() else {
        return Err(McpAppError::InvalidMetadata);
    };
    if array.len() > MAX_CSP_ORIGINS {
        return Err(McpAppError::TooManyCspOrigins {
            directive,
            limit: MAX_CSP_ORIGINS,
        });
    }
    let mut origins = Vec::with_capacity(array.len());
    for item in array {
        let Some(raw) = item.as_str() else {
            return Err(McpAppError::InvalidMetadata);
        };
        let normalized = validate_csp_origin(raw, directive)?;
        if !origins.contains(&normalized) {
            origins.push(normalized);
        }
    }
    Ok(origins)
}

/// Validate a single CSP origin entry.
///
/// Rejects wildcards (`*`), CSP keywords (`'unsafe-eval'`), non-HTTPS schemes
/// (`http:`, `javascript:`, `data:`), private/loopback IPs, header-injection
/// delimiters (`;`, whitespace, control chars), and paths/queries.
fn validate_csp_origin(raw: &str, directive: &'static str) -> Result<String, McpAppError> {
    let err = || McpAppError::InvalidCspOrigin {
        directive,
        value: raw.to_owned(),
    };
    if raw.is_empty()
        || raw.len() > 256
        || raw.contains('*')
        || raw.contains(';')
        || raw.contains('\'')
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(err());
    }
    let url = validate_oauth_endpoint(raw).map_err(|_| err())?;
    // Origins must not carry path/query suffixes beyond optional trailing `/`.
    if (url.path() != "/" && !url.path().is_empty()) || url.query().is_some() {
        return Err(err());
    }
    Ok(url.origin().ascii_serialization())
}

/// Validated MCP App UI resource ready to be mounted inside a sandboxed
/// iframe/webview host boundary (`INT-035`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpAppResource {
    pub uri: McpAppUri,
    pub html: String,
    pub ui_meta: McpAppUiMeta,
}

impl McpAppResource {
    /// Validate a resource fetched via `resources/read` as a SEP-1865 MCP App.
    pub fn validate(
        uri: &str,
        mime_type: Option<&str>,
        html: String,
        meta: Option<&serde_json::Map<String, serde_json::Value>>,
    ) -> Result<Self, McpAppError> {
        let uri = McpAppUri::parse(uri)?;
        validate_app_mime_type(mime_type)?;
        if html.len() > MAX_APP_HTML_BYTES {
            return Err(McpAppError::HtmlTooLarge {
                size: html.len(),
                limit: MAX_APP_HTML_BYTES,
            });
        }
        let ui_meta = parse_ui_meta(meta)?;
        Ok(Self { uri, html, ui_meta })
    }
}

/// Host-side policy bounding what a sandboxed MCP App is permitted to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McpAppHostPolicy {
    /// Whether to honor `_meta.ui.allowPopups = true`. Default: `false`.
    pub allow_declared_popups: bool,
    /// Whether to allow declared `connectDomains` in `connect-src`. Default: `true`.
    pub allow_declared_connect: bool,
    /// Maximum viewport width accepted in `ui/notifications/size-changed`.
    pub max_width: u32,
    /// Maximum viewport height accepted in `ui/notifications/size-changed`.
    pub max_height: u32,
}

impl Default for McpAppHostPolicy {
    fn default() -> Self {
        Self {
            allow_declared_popups: false,
            allow_declared_connect: true,
            max_width: 4096,
            max_height: 8192,
        }
    }
}

/// Strict unique-origin CSP-sandboxed iframe/webview host boundary generated
/// for one validated MCP App resource (`INT-035`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpAppSandboxBoundary {
    pub uri: McpAppUri,
    /// Iframe `sandbox` attribute value (always includes `allow-scripts`,
    /// NEVER `allow-same-origin` or `allow-top-navigation`).
    pub sandbox_attribute: String,
    /// Strict `Content-Security-Policy` header/meta directive string.
    pub content_security_policy: String,
    /// `Referrer-Policy` enforced on the sandboxed frame.
    pub referrer_policy: String,
    /// `Permissions-Policy` denying hardware and clipboard capabilities.
    pub permissions_policy: String,
}

impl McpAppSandboxBoundary {
    /// Build a strict sandbox boundary from a validated [`McpAppResource`] and
    /// host policy.
    pub fn build(resource: &McpAppResource, policy: McpAppHostPolicy) -> Result<Self, McpAppError> {
        let mut sandbox_flags = vec!["allow-scripts"];
        if resource.ui_meta.allow_popups && policy.allow_declared_popups {
            sandbox_flags.push("allow-popups");
            sandbox_flags.push("allow-popups-to-escape-sandbox");
        }
        let sandbox_attribute = sandbox_flags.join(" ");

        let connect_src =
            if policy.allow_declared_connect && !resource.ui_meta.csp.connect_domains.is_empty() {
                resource.ui_meta.csp.connect_domains.join(" ")
            } else {
                "'none'".to_owned()
            };
        let img_src = if resource.ui_meta.csp.resource_domains.is_empty() {
            "'none'".to_owned()
        } else {
            format!("data: {}", resource.ui_meta.csp.resource_domains.join(" "))
        };
        let media_font_src = if resource.ui_meta.csp.resource_domains.is_empty() {
            "'none'".to_owned()
        } else {
            resource.ui_meta.csp.resource_domains.join(" ")
        };
        let frame_src = if resource.ui_meta.csp.frame_domains.is_empty() {
            "'none'".to_owned()
        } else {
            resource.ui_meta.csp.frame_domains.join(" ")
        };

        let content_security_policy = format!(
            "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src {connect_src}; img-src {img_src}; font-src {media_font_src}; media-src {media_font_src}; frame-src {frame_src}; base-uri 'none'; form-action 'none'; object-src 'none'; frame-ancestors 'none'"
        );

        let boundary = Self {
            uri: resource.uri.clone(),
            sandbox_attribute,
            content_security_policy,
            referrer_policy: "no-referrer".to_owned(),
            permissions_policy:
                "camera=(), microphone=(), geolocation=(), payment=(), usb=(), clipboard-read=(), clipboard-write=()"
                    .to_owned(),
        };
        boundary.verify_invariants()?;
        Ok(boundary)
    }

    /// Defense-in-depth invariant check verifying no forbidden sandbox flag
    /// ever appears in `sandbox_attribute`.
    pub fn verify_invariants(&self) -> Result<(), McpAppError> {
        const FORBIDDEN_FLAGS: [&str; 6] = [
            "allow-same-origin",
            "allow-top-navigation",
            "allow-top-navigation-by-user-activation",
            "allow-top-navigation-to-custom-protocols",
            "allow-modals",
            "allow-pointer-lock",
        ];
        for flag in self.sandbox_attribute.split_whitespace() {
            if FORBIDDEN_FLAGS.contains(&flag) {
                return Err(McpAppError::ForbiddenSandboxFlag {
                    flag: flag.to_owned(),
                });
            }
        }
        Ok(())
    }
}

/// JSON-RPC 2.0 request ID accepted from the `postMessage` bridge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum BridgeRequestId {
    Number(i64),
    String(String),
}

/// Validated inbound action from a sandboxed MCP App over `postMessage`
/// (`INT-035`).
#[derive(Debug, Clone, PartialEq)]
pub enum BridgeAction {
    Initialize {
        id: BridgeRequestId,
        app_name: Option<String>,
        app_version: Option<String>,
        protocol_version: Option<String>,
    },
    SizeChanged {
        width: u32,
        height: u32,
    },
    /// Routed back to the gateway's MCP tool policy check.
    ///
    /// `approval` is ALWAYS [`Approval::NotRequested`]: an MCP App cannot
    /// approve its own tool calls or override gateway grants.
    ToolCall {
        id: BridgeRequestId,
        tool: String,
        arguments: serde_json::Map<String, serde_json::Value>,
        approval: Approval,
    },
}

/// Methods that indicate an attempted privilege escalation out of the MCP App
/// sandbox (`INT-035`, `INV-004`).
const PRIVILEGED_PREFIXES: [&str; 9] = [
    "vault/",
    "approval/",
    "approvals/",
    "grants/",
    "grant/",
    "chrome/",
    "host/",
    "settings/",
    "gateway/",
];

/// Parse and validate one inbound `postMessage` JSON-RPC 2.0 frame from a
/// sandboxed MCP App against the narrow allowlist (`ui/initialize`,
/// `ui/notifications/size-changed`, `tools/call`).
pub fn parse_bridge_message(
    raw: &str,
    policy: McpAppHostPolicy,
) -> Result<BridgeAction, McpAppError> {
    if raw.len() > MAX_BRIDGE_MESSAGE_BYTES {
        return Err(McpAppError::BridgePayloadTooLarge {
            size: raw.len(),
            limit: MAX_BRIDGE_MESSAGE_BYTES,
        });
    }
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(McpAppError::BridgeMalformedJson)?;
    let Some(obj) = value.as_object() else {
        return Err(McpAppError::BridgeInvalidEnvelope);
    };
    if obj.get("jsonrpc").and_then(serde_json::Value::as_str) != Some("2.0") {
        return Err(McpAppError::BridgeInvalidEnvelope);
    }
    let Some(method) = obj.get("method").and_then(serde_json::Value::as_str) else {
        return Err(McpAppError::BridgeInvalidEnvelope);
    };

    let lower = method.to_ascii_lowercase();
    if PRIVILEGED_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(prefix))
        || matches!(
            lower.as_str(),
            "eval" | "dom/inject" | "sampling/createmessage" | "elicitation/create"
        )
    {
        return Err(McpAppError::BridgePrivilegeEscalation {
            method: method.to_owned(),
        });
    }

    let params = obj.get("params").and_then(serde_json::Value::as_object);

    match method {
        "ui/initialize" => {
            let id = parse_request_id(obj.get("id"))?;
            let app_info = params
                .and_then(|p| p.get("appInfo"))
                .and_then(serde_json::Value::as_object);
            let app_name = app_info
                .and_then(|info| info.get("name"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            let app_version = app_info
                .and_then(|info| info.get("version"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            let protocol_version = params
                .and_then(|p| p.get("protocolVersion"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            Ok(BridgeAction::Initialize {
                id,
                app_name,
                app_version,
                protocol_version,
            })
        }
        "ui/notifications/size-changed" => {
            let Some(params) = params else {
                return Err(McpAppError::InvalidSizeNotification);
            };
            let width = parse_dimension(params.get("width"), policy.max_width)?;
            let height = parse_dimension(params.get("height"), policy.max_height)?;
            Ok(BridgeAction::SizeChanged { width, height })
        }
        "tools/call" => {
            let id = parse_request_id(obj.get("id"))?;
            let Some(params) = params else {
                return Err(McpAppError::BridgeInvalidEnvelope);
            };
            // Reject any attempt to smuggle an approval override into params.
            if params.contains_key("approval")
                || params.contains_key("approved")
                || params.contains_key("bypassPolicy")
            {
                return Err(McpAppError::BridgePrivilegeEscalation {
                    method: "tools/call (approval override)".to_owned(),
                });
            }
            let Some(tool) = params
                .get("name")
                .and_then(serde_json::Value::as_str)
                .filter(|name| !name.is_empty() && !name.chars().any(char::is_control))
            else {
                return Err(McpAppError::BridgeInvalidEnvelope);
            };
            let arguments = match params.get("arguments") {
                None | Some(serde_json::Value::Null) => serde_json::Map::new(),
                Some(serde_json::Value::Object(map)) => map.clone(),
                Some(_) => return Err(McpAppError::BridgeInvalidEnvelope),
            };
            Ok(BridgeAction::ToolCall {
                id,
                tool: tool.to_owned(),
                arguments,
                // Hard-coded: an MCP App may NEVER self-approve a tool call.
                approval: Approval::NotRequested,
            })
        }
        other => Err(McpAppError::BridgeMethodForbidden {
            method: other.to_owned(),
        }),
    }
}

/// Build the JSON-RPC 2.0 response sent back to the sandboxed iframe after
/// `ui/initialize`. Exposes strictly non-privileged host capabilities.
pub fn build_initialize_response(id: BridgeRequestId, protocol_version: &str) -> serde_json::Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "protocolVersion": protocol_version,
            "hostInfo": {
                "name": "agent206-mcp-apps-host",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "hostCapabilities": {
                "toolsCall": { "policyGated": true },
                "sizeNotifications": true,
                "privilegedChromeAccess": false,
                "vaultAccess": false
            }
        }
    })
}

fn parse_request_id(raw: Option<&serde_json::Value>) -> Result<BridgeRequestId, McpAppError> {
    match raw {
        Some(serde_json::Value::Number(n)) => n
            .as_i64()
            .map(BridgeRequestId::Number)
            .ok_or(McpAppError::BridgeInvalidEnvelope),
        Some(serde_json::Value::String(s)) if !s.is_empty() && s.len() <= 256 => {
            Ok(BridgeRequestId::String(s.clone()))
        }
        _ => Err(McpAppError::BridgeInvalidEnvelope),
    }
}

fn parse_dimension(raw: Option<&serde_json::Value>, max: u32) -> Result<u32, McpAppError> {
    let Some(val) = raw.and_then(serde_json::Value::as_f64) else {
        return Err(McpAppError::InvalidSizeNotification);
    };
    if !val.is_finite() || val < 1.0 || val > f64::from(max) {
        return Err(McpAppError::InvalidSizeNotification);
    }
    Ok(val.round() as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// INT-035: Validates ui:// scheme, MIME type, and _meta.ui CSP origins.
    #[test]
    fn validates_ui_resource_scheme_mime_type_and_csp_metadata() {
        let mut meta = serde_json::Map::new();
        meta.insert(
            "ui".into(),
            serde_json::json!({
                "csp": {
                    "connectDomains": ["https://api.example.com"],
                    "resourceDomains": ["https://cdn.example.com"]
                },
                "domain": "widget.example.com",
                "prefersBorder": true,
                "allowPopups": false
            }),
        );
        let app = McpAppResource::validate(
            "ui://analytics/dashboard",
            Some("text/html;profile=mcp-app"),
            "<!doctype html><html><body>OK</body></html>".into(),
            Some(&meta),
        )
        .unwrap();
        let boundary = McpAppSandboxBoundary::build(&app, McpAppHostPolicy::default()).unwrap();

        assert_eq!(boundary.sandbox_attribute, "allow-scripts");
        assert!(!boundary.sandbox_attribute.contains("allow-same-origin"));
        assert!(!boundary.sandbox_attribute.contains("allow-top-navigation"));
        assert!(!boundary.sandbox_attribute.contains("allow-popups"));
        assert!(
            boundary
                .content_security_policy
                .starts_with("default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src https://api.example.com; img-src data: https://cdn.example.com;")
        );
        assert!(
            boundary
                .content_security_policy
                .ends_with("frame-ancestors 'none'")
        );

        // Wrong scheme or missing profile=mcp-app are rejected.
        assert!(matches!(
            McpAppResource::validate(
                "https://evil.example.com/app.html",
                Some("text/html;profile=mcp-app"),
                "<html/>".into(),
                None
            ),
            Err(McpAppError::InvalidScheme { .. })
        ));
        assert!(matches!(
            McpAppResource::validate(
                "ui://analytics/dashboard",
                Some("text/html"),
                "<html/>".into(),
                None
            ),
            Err(McpAppError::InvalidMimeType { .. })
        ));
    }

    /// INT-035: Rejects wildcards, CSP injection, non-HTTPS, and private IPs in `_meta.ui.csp`.
    #[test]
    fn rejects_unsafe_csp_origins_and_csp_injection() {
        for bad in [
            "*",
            "https://*.example.com",
            "http://api.example.com",
            "javascript:alert(1)",
            "https://127.0.0.1",
            "https://169.254.169.254",
            "https://api.example.com; script-src 'unsafe-eval'",
            "'unsafe-eval'",
        ] {
            let mut meta = serde_json::Map::new();
            meta.insert(
                "ui".into(),
                serde_json::json!({ "csp": { "connectDomains": [bad] } }),
            );
            let res = McpAppResource::validate(
                "ui://widget/panel",
                Some("text/html;profile=mcp-app"),
                "<html/>".into(),
                Some(&meta),
            );
            assert!(
                matches!(res, Err(McpAppError::InvalidCspOrigin { .. })),
                "expected InvalidCspOrigin for {bad}, got {res:?}"
            );
        }
    }

    /// INT-035: Popups require both resource declaration AND explicit host opt-in;
    /// allow-same-origin and allow-top-navigation are NEVER permitted.
    #[test]
    fn sandbox_popups_require_both_declaration_and_host_opt_in() {
        let mut meta = serde_json::Map::new();
        meta.insert("ui".into(), serde_json::json!({ "allowPopups": true }));
        let app = McpAppResource::validate(
            "ui://widget/panel",
            Some("text/html;profile=mcp-app"),
            "<html/>".into(),
            Some(&meta),
        )
        .unwrap();

        let default_boundary =
            McpAppSandboxBoundary::build(&app, McpAppHostPolicy::default()).unwrap();
        assert_eq!(default_boundary.sandbox_attribute, "allow-scripts");

        let opt_in_policy = McpAppHostPolicy {
            allow_declared_popups: true,
            ..McpAppHostPolicy::default()
        };
        let popup_boundary = McpAppSandboxBoundary::build(&app, opt_in_policy).unwrap();
        assert_eq!(
            popup_boundary.sandbox_attribute,
            "allow-scripts allow-popups allow-popups-to-escape-sandbox"
        );
        assert!(
            !popup_boundary
                .sandbox_attribute
                .contains("allow-same-origin")
        );
        assert!(
            !popup_boundary
                .sandbox_attribute
                .contains("allow-top-navigation")
        );
    }

    /// INT-035: postMessage JSON-RPC bridge allowlists only ui/initialize,
    /// ui/notifications/size-changed, and policy-gated tools/call, rejecting
    /// privilege escalation and approval smuggling.
    #[test]
    fn postmessage_bridge_enforces_allowlist_and_blocks_privilege_escalation() {
        let policy = McpAppHostPolicy::default();

        let init = parse_bridge_message(
            r#"{"jsonrpc":"2.0","id":1,"method":"ui/initialize","params":{"protocolVersion":"2026-01-26","appInfo":{"name":"chart","version":"1.0"}}}"#,
            policy,
        )
        .unwrap();
        assert!(matches!(
            init,
            BridgeAction::Initialize {
                id: BridgeRequestId::Number(1),
                ..
            }
        ));

        let resize = parse_bridge_message(
            r#"{"jsonrpc":"2.0","method":"ui/notifications/size-changed","params":{"width":640,"height":480}}"#,
            policy,
        )
        .unwrap();
        assert_eq!(
            resize,
            BridgeAction::SizeChanged {
                width: 640,
                height: 480
            }
        );

        let tool_call = parse_bridge_message(
            r#"{"jsonrpc":"2.0","id":"req-9","method":"tools/call","params":{"name":"query","arguments":{"limit":10}}}"#,
            policy,
        )
        .unwrap();
        match tool_call {
            BridgeAction::ToolCall {
                id,
                tool,
                arguments,
                approval,
            } => {
                assert_eq!(id, BridgeRequestId::String("req-9".into()));
                assert_eq!(tool, "query");
                assert_eq!(arguments.get("limit"), Some(&serde_json::json!(10)));
                assert_eq!(
                    approval,
                    Approval::NotRequested,
                    "MCP App tool call must never be self-approved"
                );
            }
            other => panic!("expected ToolCall, got {other:?}"),
        }

        // Privilege escalation methods and approval smuggling are rejected.
        for forbidden in [
            r#"{"jsonrpc":"2.0","id":2,"method":"vault/readSecret","params":{"name":"api-key"}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"approval/approve","params":{"id":"a1"}}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"grants/widen","params":{"capability":"execute"}}"#,
            r#"{"jsonrpc":"2.0","id":5,"method":"chrome/injectCss","params":{"css":"body{}"}}"#,
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"query","approved":true}}"#,
            r#"{"jsonrpc":"2.0","id":7,"method":"sampling/createMessage","params":{}}"#,
        ] {
            assert!(
                matches!(
                    parse_bridge_message(forbidden, policy),
                    Err(McpAppError::BridgePrivilegeEscalation { .. })
                ),
                "expected BridgePrivilegeEscalation for {forbidden}"
            );
        }

        // Arbitrary unknown methods are rejected by allowlist.
        assert!(matches!(
            parse_bridge_message(
                r#"{"jsonrpc":"2.0","id":8,"method":"custom/anything","params":{}}"#,
                policy
            ),
            Err(McpAppError::BridgeMethodForbidden { .. })
        ));
    }
}
