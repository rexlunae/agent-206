//! Isolated-profile interactive browser host driver (`INT-082`, `INT-026`).
//!
//! Each session owns an ephemeral, mode-0700 profile directory (`--user-data-dir`),
//! never touching the user's real browser profile, and communicates with Chromium
//! over a private inherited pipe (`--remote-debugging-pipe`, no TCP listener).
//! Navigation and every intercepted browser request (redirects and subresources)
//! validate URL schemes (`http:`/`https:` only for documents) and reuse
//! [`crate::network::public_address`] to refuse private, loopback, and link-local
//! destinations before Chromium connects. Pages are inspected for CAPTCHA /
//! anti-bot gates and payment/checkout flows — including immediately before every
//! click, type, or secret injection — so automated actions halt cleanly instead
//! of attempting bypasses or unapproved checkouts. Brokered vault secret
//! injection (`FillSecret`) verifies the live page's exact origin via CDP and
//! injects the secret directly without exposing it to guest memory, replies, DOM
//! echoes, or logs.
use super::failure;
use crate::network::{Net, public_address};
use a206_core::Ignore;
use a206_extensions::abi::{
    BrowserActionResult, BrowserConsoleEntry, BrowserConsoleLogs, BrowserElement,
    BrowserNavigation, BrowserReply, BrowserRequest, BrowserScreenshot, BrowserSessionInfo,
    BrowserSnapshot, BrowserStopReason, HostErrorCode, HostFailure, HostReply,
};
use base64::Engine as _;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    future::Future,
    net::IpAddr,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    sync::{Notify, mpsc, oneshot},
    task::JoinSet,
};
use url::Url;
use zeroize::Zeroizing;

/// Most concurrent isolated browser sessions one gateway holds.
pub const MAX_SESSIONS: usize = 8;
/// Default character bound on [`BrowserRequest::Snapshot`] page text.
pub const DEFAULT_SNAPSHOT_CHARS: usize = 16_384;
/// Hard ceiling on [`BrowserRequest::Snapshot`] page text.
pub const MAX_SNAPSHOT_CHARS: usize = 65_536;
/// Hard ceiling on interactive elements returned by a snapshot.
pub const MAX_ELEMENTS: usize = 64;
/// Hard ceiling on PNG screenshot payload returned to the guest.
pub const MAX_SCREENSHOT_BYTES: usize = 512 * 1024;
/// Default console entries returned by [`BrowserRequest::ConsoleLogs`].
pub const DEFAULT_CONSOLE_ENTRIES: usize = 50;
/// Hard ceiling on console entries buffered per session.
pub const MAX_CONSOLE_ENTRIES: usize = 200;
/// Hard ceiling on bytes kept per console log message.
pub const MAX_CONSOLE_MESSAGE: usize = 1024;
/// Longest CSS selector accepted by click/type/fill requests.
pub const MAX_SELECTOR_LEN: usize = 512;
/// Longest non-secret text typed in a single `Type` call.
pub const MAX_TYPE_LEN: usize = 16 * 1024;
/// Largest single NUL-delimited CDP frame accepted from Chromium.
const MAX_CDP_FRAME_BYTES: usize = 16 * 1024 * 1024;
/// Number of recent navigation loader outcomes retained per session.
const MAX_TRACKED_LOADERS: usize = 64;
/// Timeout for a single CDP command roundtrip.
pub const CDP_TIMEOUT: Duration = Duration::from_secs(8);
/// Timeout for launching Chromium and attaching its initial page target.
pub const LAUNCH_TIMEOUT: Duration = Duration::from_secs(10);
/// Timeout for DNS resolution during navigation/request SSRF checks.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);

/// Boxed future returned by browser driver traits.
pub type BrowserFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Structured error from the isolated browser host capability.
/// Never carries secret values, credentialed URLs, or host filesystem paths.
#[derive(Debug, thiserror::Error)]
pub enum BrowserError {
    #[error("invalid browser URL")]
    InvalidUrl(#[source] url::ParseError),
    #[error("only http:// and https:// URLs are permitted for browser navigation")]
    DisallowedScheme,
    #[error("browser URLs must not contain embedded credentials")]
    CredentialsInUrl,
    #[error("browser URL has no host")]
    MissingHost,
    #[error("browser URL has an opaque origin")]
    OpaqueOrigin,
    #[error("invalid exact origin: expected `scheme://host[:port]` without path or credentials")]
    InvalidOrigin,
    #[error("destination resolves to a private, reserved or local address")]
    PrivateAddress,
    #[error("could not resolve the browser destination host")]
    Resolve(#[source] std::io::Error),
    #[error("resolving the browser destination host timed out")]
    ResolveTimeout(#[source] tokio::time::error::Elapsed),
    #[error("too many isolated browser sessions are open (limit {MAX_SESSIONS})")]
    TooManySessions,
    #[error("browser session `{0}` was not found")]
    SessionNotFound(String),
    #[error("could not create isolated browser profile directory")]
    ProfileIo(#[source] std::io::Error),
    #[error("no Chromium/Chrome executable found (set CHROME_PATH or install Chromium)")]
    BrowserNotFound,
    #[error("isolated browser pipe transport is only supported on Unix platforms")]
    #[cfg_attr(unix, expect(dead_code, reason = "used on non-Unix platforms"))]
    UnsupportedPlatform,
    #[error("could not start isolated Chromium process")]
    LaunchIo(#[source] std::io::Error),
    #[error("isolated Chromium process did not initialize its private DevTools pipe in time")]
    LaunchTimeout,
    #[error("browser navigation failed: {reason}")]
    NavigationFailed { reason: String },
    #[error("CDP transport failed: {0}")]
    Transport(String),
    #[error("CDP command `{method}` failed: {message}")]
    CdpProtocol { method: String, message: String },
    #[error("CDP command `{0}` timed out")]
    Timeout(String),
    #[error("invalid selector or input: {0}")]
    InvalidInput(String),
    #[error("element matching selector was not found")]
    ElementNotFound,
    #[error("element matching selector is not interactable: {0}")]
    ElementNotInteractable(String),
    #[error("automated interaction refused: session is halted ({reason}) — {detail}")]
    HaltedOnGate {
        reason: &'static str,
        detail: String,
    },
    #[error("automated interaction refused: selector targets a CAPTCHA or anti-bot widget")]
    CaptchaSelectorRefused,
    #[error(
        "vault secret injection refused: page origin `{actual}` does not match required exact origin `{expected}`"
    )]
    OriginMismatch { expected: String, actual: String },
    #[error(
        "vault secret injection refused: no authenticated vault broker with exact-origin binding is configured"
    )]
    SecretBrokerUnavailable,
    #[error("vault secret injection denied by broker: {0}")]
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "built by broker adapters; none is wired yet, so FillSecret fails closed"
        )
    )]
    SecretDenied(String),
    #[error("internal browser manager lock poisoned")]
    Poisoned,
}

impl BrowserError {
    /// Convert to a structured [`HostFailure`] for the extension worker.
    pub fn to_host_failure(&self) -> HostFailure {
        tracing::warn!(
            error = self as &dyn std::error::Error,
            "extension browser host call failed"
        );
        let code = match self {
            Self::InvalidUrl(_)
            | Self::DisallowedScheme
            | Self::CredentialsInUrl
            | Self::MissingHost
            | Self::OpaqueOrigin
            | Self::InvalidOrigin
            | Self::InvalidInput(_) => HostErrorCode::Invalid,
            Self::PrivateAddress
            | Self::HaltedOnGate { .. }
            | Self::CaptchaSelectorRefused
            | Self::OriginMismatch { .. }
            | Self::SecretBrokerUnavailable
            | Self::SecretDenied(_) => HostErrorCode::Denied,
            Self::SessionNotFound(_) | Self::ElementNotFound => HostErrorCode::NotFound,
            Self::ElementNotInteractable(_) => HostErrorCode::Conflict,
            Self::TooManySessions => HostErrorCode::Budget,
            Self::BrowserNotFound | Self::UnsupportedPlatform => HostErrorCode::Unsupported,
            Self::ProfileIo(_) | Self::LaunchIo(_) | Self::Poisoned => HostErrorCode::Io,
            Self::Resolve(_)
            | Self::NavigationFailed { .. }
            | Self::Transport(_)
            | Self::CdpProtocol { .. } => HostErrorCode::Network,
            Self::ResolveTimeout(_) | Self::LaunchTimeout | Self::Timeout(_) => {
                HostErrorCode::Timeout
            }
        };
        failure(code, &self.to_string())
    }
}

/// Policy knobs for the isolated browser host capability.
#[derive(Debug, Clone, Default)]
pub struct BrowserPolicy {
    /// Lowercase hostnames explicitly permitted even when resolving to private
    /// or loopback addresses. Empty by default (strict public-only SSRF guard).
    pub allow_private_hosts: Vec<String>,
}

impl BrowserPolicy {
    fn allows_private(&self, host: &str) -> bool {
        let lower = host.to_ascii_lowercase();
        self.allow_private_hosts
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(&lower))
    }
}

/// A validated navigation target with its canonical exact origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedUrl {
    pub url: Url,
    pub origin: String,
}

async fn validate_host_and_credentials(
    url: &Url,
    policy: &BrowserPolicy,
    net: &dyn Net,
) -> Result<(), BrowserError> {
    if !url.username().is_empty() || url.password().is_some() {
        return Err(BrowserError::CredentialsInUrl);
    }
    let host_str = url.host_str().ok_or(BrowserError::MissingHost)?;
    if !policy.allows_private(host_str) {
        let lower = host_str.trim_end_matches('.').to_ascii_lowercase();
        if lower == "localhost" || lower.ends_with(".localhost") {
            return Err(BrowserError::PrivateAddress);
        }
        match url.host() {
            Some(url::Host::Ipv4(ip)) => {
                if !public_address(IpAddr::V4(ip)) {
                    return Err(BrowserError::PrivateAddress);
                }
            }
            Some(url::Host::Ipv6(ip)) => {
                if !public_address(IpAddr::V6(ip)) {
                    return Err(BrowserError::PrivateAddress);
                }
            }
            Some(url::Host::Domain(domain)) => {
                let answers = tokio::time::timeout(RESOLVE_TIMEOUT, net.resolve(domain))
                    .await
                    .map_err(BrowserError::ResolveTimeout)?
                    .map_err(BrowserError::Resolve)?;
                if answers.is_empty() || !answers.iter().all(|addr| public_address(addr.ip())) {
                    return Err(BrowserError::PrivateAddress);
                }
            }
            None => return Err(BrowserError::MissingHost),
        }
    }
    Ok(())
}

/// Validate a browser navigation URL against scheme, credential, and public-IP
/// SSRF rules (`INT-082`, reusing [`crate::network::public_address`]).
pub async fn validate_navigation_url(
    raw: &str,
    policy: &BrowserPolicy,
    net: &dyn Net,
) -> Result<ValidatedUrl, BrowserError> {
    let url = Url::parse(raw).map_err(BrowserError::InvalidUrl)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(BrowserError::DisallowedScheme);
    }
    validate_host_and_credentials(&url, policy, net).await?;
    let origin = url.origin().ascii_serialization();
    if origin == "null" || origin.is_empty() {
        return Err(BrowserError::OpaqueOrigin);
    }
    Ok(ValidatedUrl { url, origin })
}

/// Validate a CDP-intercepted browser request (top-level document, redirect hop,
/// or subresource) BEFORE Chromium opens a network connection.
pub(crate) async fn validate_intercepted_request_url(
    raw_url: &str,
    resource_type: &str,
    policy: &BrowserPolicy,
    net: &dyn Net,
) -> Result<(), BrowserError> {
    let is_document = resource_type.eq_ignore_ascii_case("Document");
    if is_document && raw_url == "about:blank" {
        return Ok(());
    }
    if !is_document && (raw_url.starts_with("data:") || raw_url.starts_with("blob:")) {
        return Ok(());
    }
    let parsed = Url::parse(raw_url).map_err(BrowserError::InvalidUrl)?;
    match parsed.scheme() {
        "http" | "https" => {
            validate_navigation_url(raw_url, policy, net).await?;
            Ok(())
        }
        "ws" | "wss" if !is_document => validate_host_and_credentials(&parsed, policy, net).await,
        _ => Err(BrowserError::DisallowedScheme),
    }
}

/// Validate an exact origin string (`http://host[:port]` or `https://host[:port]`).
pub fn validate_exact_origin(raw: &str) -> Result<String, BrowserError> {
    let parsed = Url::parse(raw).map_err(|_| BrowserError::InvalidOrigin)?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(BrowserError::InvalidOrigin);
    }
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(BrowserError::InvalidOrigin);
    }
    let canonical = parsed.origin().ascii_serialization();
    if canonical == "null" || canonical != raw {
        return Err(BrowserError::InvalidOrigin);
    }
    Ok(canonical)
}

/// Signals extracted from a page for CAPTCHA / anti-bot and payment gate detection.
#[derive(Debug, Clone, Default)]
pub struct PageSignals<'a> {
    pub url: &'a str,
    pub title: &'a str,
    pub text: &'a str,
    pub markers: &'a [String],
}

/// Check whether `raw_url` belongs to a verified hosted checkout origin.
fn hosted_checkout_reason(raw_url: &str) -> Option<&'static str> {
    let parsed = Url::parse(raw_url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let path = parsed.path().to_ascii_lowercase();
    if host == "checkout.stripe.com" {
        return Some("Stripe hosted checkout detected");
    }
    if host == "pay.google.com" {
        return Some("Google Pay checkout detected");
    }
    if host == "checkout.shopify.com" {
        return Some("Shopify checkout detected");
    }
    if (host == "paypal.com" || host.ends_with(".paypal.com"))
        && (path.starts_with("/checkout") || path.starts_with("/webapps/hermes"))
    {
        return Some("PayPal checkout detected");
    }
    None
}

/// Check whether a DOM/iframe marker represents an embedded payment control iframe
/// (as opposed to a site-wide payment library `<script>` tag).
fn is_payment_iframe_marker(marker: &str) -> bool {
    let Some(src) = marker.strip_prefix("iframe:") else {
        return false;
    };
    if hosted_checkout_reason(src).is_some() {
        return true;
    }
    let Ok(parsed) = Url::parse(src) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    if host == "js.stripe.com" {
        let rest = format!("{}?{}", parsed.path(), parsed.query().unwrap_or_default())
            .to_ascii_lowercase();
        return rest.contains("elements-inner")
            || rest.contains("payment-element")
            || rest.contains("card")
            || rest.contains("payment");
    }
    false
}

/// Detect CAPTCHA / anti-bot gates (`CaptchaRequired`) and payment / checkout
/// pages (`PaymentApprovalRequired`) so automated browsing halts cleanly instead
/// of attempting to bypass them (`INT-026`, `INT-082`).
pub fn detect_stop_reason(signals: &PageSignals<'_>) -> Option<(BrowserStopReason, String)> {
    let url = signals.url.to_ascii_lowercase();
    let title = signals.title.to_ascii_lowercase();
    let text = signals.text.to_ascii_lowercase();
    let markers: Vec<String> = signals
        .markers
        .iter()
        .map(|m| m.to_ascii_lowercase())
        .collect();
    let has_marker = |needle: &str| markers.iter().any(|m| m.contains(needle));

    // 1. CAPTCHA / anti-bot challenges (never bypassed).
    const CAPTCHA_MARKERS: &[(&str, &str)] = &[
        ("google.com/recaptcha", "reCAPTCHA challenge detected"),
        ("gstatic.com/recaptcha", "reCAPTCHA widget detected"),
        ("g-recaptcha", "reCAPTCHA widget detected"),
        ("recaptcha-checkbox", "reCAPTCHA widget detected"),
        ("hcaptcha.com", "hCaptcha challenge detected"),
        ("h-captcha", "hCaptcha widget detected"),
        ("data-hcaptcha", "hCaptcha widget detected"),
        (
            "challenges.cloudflare.com/turnstile",
            "Cloudflare Turnstile challenge detected",
        ),
        ("cf-turnstile", "Cloudflare Turnstile widget detected"),
        ("cf-challenge", "Cloudflare anti-bot challenge detected"),
        (
            "cdn-cgi/challenge-platform",
            "Cloudflare anti-bot challenge detected",
        ),
        ("altcha-widget", "Altcha proof-of-work challenge detected"),
        ("altcha.org", "Altcha challenge detected"),
        ("data-altcha", "Altcha challenge detected"),
        ("arkoselabs", "Arkose Labs anti-bot challenge detected"),
        ("funcaptcha", "FunCaptcha challenge detected"),
        ("px-captcha", "PerimeterX anti-bot challenge detected"),
        ("datadome", "DataDome anti-bot challenge detected"),
    ];
    for (needle, reason) in CAPTCHA_MARKERS {
        if has_marker(needle) || url.contains(needle) {
            return Some((BrowserStopReason::CaptchaRequired, (*reason).into()));
        }
    }

    if title.contains("just a moment")
        && (text.contains("cloudflare")
            || text.contains("verify you are human")
            || text.contains("checking your browser"))
    {
        return Some((
            BrowserStopReason::CaptchaRequired,
            "Cloudflare browser verification interstitial detected".into(),
        ));
    }

    const CAPTCHA_PHRASES: &[&str] = &[
        "verify you are human",
        "are you a robot",
        "i'm not a robot",
        "complete the captcha",
        "solve the captcha",
        "human verification required",
        "checking your browser before accessing",
        "security check to access",
    ];
    for phrase in CAPTCHA_PHRASES {
        if text.contains(phrase) || title.contains(phrase) {
            return Some((
                BrowserStopReason::CaptchaRequired,
                format!("human verification prompt detected (`{phrase}`)"),
            ));
        }
    }

    // 2. Payment / checkout flows (require explicit user approval).
    if let Some(reason) = hosted_checkout_reason(signals.url) {
        return Some((BrowserStopReason::PaymentApprovalRequired, reason.into()));
    }

    // Strong payment controls: actual card/CVV fields or mounted payment iframes.
    const STRONG_PAYMENT_MARKERS: &[&str] = &[
        "cc-number",
        "cc-csc",
        "cc-exp",
        "data-stripe",
        "card-number",
        "cardnumber",
        "cvv",
        "cvc",
    ];
    let has_strong_payment_control = STRONG_PAYMENT_MARKERS.iter().any(|m| {
        markers
            .iter()
            .any(|marker| !marker.starts_with("script:") && marker.contains(m))
    }) || markers.iter().any(|m| is_payment_iframe_marker(m));

    // Supporting evidence only: payment SDK scripts (e.g. Stripe.js) are commonly
    // loaded site-wide on ordinary product pages for fraud telemetry and must not
    // block non-checkout browsing on their own.
    const PAYMENT_SCRIPT_MARKERS: &[&str] = &[
        "js.stripe.com",
        "js.braintreegateway.com",
        "checkoutshopper-live.adyen.com",
        "paypal.com/sdk/js",
    ];
    let has_payment_script = PAYMENT_SCRIPT_MARKERS.iter().any(|m| has_marker(m));

    let checkout_url = url.contains("/checkout")
        || url.contains("/payment")
        || url.contains("/billing/pay")
        || title.contains("checkout")
        || title.contains("payment");
    let checkout_phrase = text.contains("place order")
        || text.contains("complete purchase")
        || text.contains("pay now")
        || text.contains("credit card number")
        || text.contains("billing address");

    if has_strong_payment_control
        || (checkout_url && checkout_phrase)
        || (has_payment_script && (checkout_url || checkout_phrase))
    {
        return Some((
            BrowserStopReason::PaymentApprovalRequired,
            "payment or checkout form detected; explicit user approval is required".into(),
        ));
    }

    None
}

/// Refuse selectors that target CAPTCHA or anti-bot challenge elements.
fn selector_targets_captcha(selector: &str) -> bool {
    let lower = selector.to_ascii_lowercase();
    [
        "recaptcha",
        "hcaptcha",
        "turnstile",
        "altcha",
        "cf-challenge",
        "px-captcha",
        "funcaptcha",
        "captcha",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// An isolated, ephemeral browser profile directory (mode 0700 on Unix) that is
/// deleted automatically when closed or dropped (`INT-082`).
#[derive(Debug)]
pub struct IsolatedProfile {
    dir: tempfile::TempDir,
}

impl IsolatedProfile {
    /// Create a fresh isolated profile under `root`.
    pub fn create(root: &Path) -> Result<Self, BrowserError> {
        std::fs::create_dir_all(root).map_err(BrowserError::ProfileIo)?;
        set_private_dir_permissions(root)?;
        let dir = tempfile::Builder::new()
            .prefix("a206-browser-profile-")
            .tempdir_in(root)
            .map_err(BrowserError::ProfileIo)?;
        set_private_dir_permissions(dir.path())?;
        Ok(Self { dir })
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }
}

#[cfg(unix)]
fn set_private_dir_permissions(path: &Path) -> Result<(), BrowserError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
        .map_err(BrowserError::ProfileIo)
}

#[cfg(not(unix))]
fn set_private_dir_permissions(_path: &Path) -> Result<(), BrowserError> {
    Ok(())
}

/// Low-level Chrome DevTools Protocol transport for one isolated page session.
/// Abstracted so unit and integration tests run deterministically without Chrome.
pub trait CdpTransport: Send + Sync {
    /// Send a CDP command (`method`, JSON `params`) and return its `result` object.
    fn send<'a>(
        &'a self,
        method: &'a str,
        params: serde_json::Value,
    ) -> BrowserFuture<'a, Result<serde_json::Value, BrowserError>>;

    /// Wait for a cross-document navigation identified by `loader_id` to finish
    /// loading. Same-document navigations omit `loaderId` and do not call this.
    fn wait_for_navigation<'a>(
        &'a self,
        _frame_id: &'a str,
        _loader_id: &'a str,
    ) -> BrowserFuture<'a, Result<(), BrowserError>> {
        Box::pin(async { Ok(()) })
    }

    /// Clear any recorded policy-blocked document error before a fresh navigation.
    fn clear_blocked_document_error(&self) {}

    /// Take the policy error if our pre-request interceptor refused the main
    /// document navigation matching `frame_id` / `loader_id`.
    fn take_blocked_document_error(
        &self,
        _frame_id: Option<&str>,
        _loader_id: Option<&str>,
    ) -> Option<BrowserError> {
        None
    }

    /// Snapshot the session's bounded console log buffer.
    fn console_entries(&self) -> Vec<BrowserConsoleEntry>;

    /// Shut down the CDP connection and terminate the underlying browser process.
    fn close<'a>(&'a self) -> BrowserFuture<'a, ()>;
}

/// Launches an isolated browser bound to a private `profile_dir` and enforcing
/// `policy` / `net` on every intercepted request.
pub trait BrowserLauncher: Send + Sync {
    fn launch<'a>(
        &'a self,
        profile_dir: &'a Path,
        policy: &'a BrowserPolicy,
        net: Arc<dyn Net>,
    ) -> BrowserFuture<'a, Result<Arc<dyn CdpTransport>, BrowserError>>;
}

/// Broker interface for exact-origin-bound vault secret injection (`INT-082`).
/// Returned values stay strictly inside the gateway host, wrapped in `Zeroizing`.
pub trait BrowserSecretBroker: Send + Sync {
    fn resolve_for_origin<'a>(
        &'a self,
        credential_name: &'a str,
        origin: &'a str,
        use_for: Option<&'a a206_broker::UseFor>,
    ) -> BrowserFuture<'a, Result<Zeroizing<String>, BrowserError>>;
}

/// Discover a real Chromium/Chrome executable via `CHROME_PATH` or standard OS paths.
pub fn discover_chromium_binary() -> Option<PathBuf> {
    if let Some(env_path) = std::env::var_os("CHROME_PATH") {
        let path = PathBuf::from(env_path);
        if path.is_file() {
            return Some(path);
        }
    }
    #[cfg(target_os = "linux")]
    const CANDIDATES: &[&str] = &[
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/usr/bin/google-chrome",
        "/usr/bin/google-chrome-stable",
        "/snap/bin/chromium",
    ];
    #[cfg(target_os = "macos")]
    const CANDIDATES: &[&str] = &[
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
    ];
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    const CANDIDATES: &[&str] = &[];

    for candidate in CANDIDATES {
        let path = PathBuf::from(candidate);
        if path.is_file() {
            return Some(path);
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            for name in ["chromium", "chromium-browser", "google-chrome"] {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

/// Build the argv list passed to Chromium for an isolated private-pipe session.
/// Never passes `--remote-debugging-port` or `--remote-debugging-address`, so no
/// local TCP listener is exposed to other processes.
pub(crate) fn chromium_launch_args(profile_dir: &Path) -> Vec<String> {
    vec![
        "--headless=new".into(),
        format!("--user-data-dir={}", profile_dir.display()),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        "--disable-extensions".into(),
        "--disable-background-networking".into(),
        "--disable-sync".into(),
        "--disable-default-apps".into(),
        "--metrics-recording-only".into(),
        "--mute-audio".into(),
        "--force-webrtc-ip-handling-policy=disable_non_proxied_udp".into(),
        "--disable-features=WebRtcHideLocalIpsWithMdns".into(),
        "--remote-debugging-pipe".into(),
        "about:blank".into(),
    ]
}

/// Real Chromium launcher using an isolated `--user-data-dir` and a private
/// inherited DevTools pipe (`--remote-debugging-pipe` on FD 3 / FD 4).
#[derive(Debug, Default)]
pub struct ChromiumLauncher;

impl BrowserLauncher for ChromiumLauncher {
    fn launch<'a>(
        &'a self,
        profile_dir: &'a Path,
        policy: &'a BrowserPolicy,
        net: Arc<dyn Net>,
    ) -> BrowserFuture<'a, Result<Arc<dyn CdpTransport>, BrowserError>> {
        let profile_dir = profile_dir.to_path_buf();
        let policy = policy.clone();
        Box::pin(async move {
            #[cfg(not(unix))]
            {
                let _ = (profile_dir, policy, net);
                return Err(BrowserError::UnsupportedPlatform);
            }
            #[cfg(unix)]
            {
                let binary = discover_chromium_binary().ok_or(BrowserError::BrowserNotFound)?;
                let args = chromium_launch_args(&profile_dir);
                // Constant POSIX redirection wrapper (zero interpolated inputs,
                // zero `unsafe`): binds inherited pipe stdin/stdout onto FD 3/4
                // for Chromium's `--remote-debugging-pipe`, points 0/1 to
                // `/dev/null`, and replaces the shell image with Chromium via
                // `exec "$@"` so no TCP listener or socket path ever exists.
                let mut child = tokio::process::Command::new("/bin/sh")
                    .arg("-c")
                    .arg("exec \"$@\" 3<&0 4>&1 </dev/null >/dev/null")
                    .arg("a206-chromium-pipe")
                    .arg(&binary)
                    .args(&args)
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::null())
                    .kill_on_drop(true)
                    .spawn()
                    .map_err(BrowserError::LaunchIo)?;

                let cdp_in = child.stdin.take().ok_or(BrowserError::LaunchTimeout)?;
                let cdp_out = child.stdout.take().ok_or(BrowserError::LaunchTimeout)?;
                let transport = tokio::time::timeout(
                    LAUNCH_TIMEOUT,
                    PipeCdpTransport::start(cdp_out, cdp_in, Some(child), policy, net),
                )
                .await
                .map_err(|_| BrowserError::LaunchTimeout)??;
                Ok(Arc::new(transport) as Arc<dyn CdpTransport>)
            }
        })
    }
}

#[derive(Debug, Clone)]
enum BlockedDocumentReason {
    PrivateAddress,
    DisallowedScheme,
    CredentialsInUrl,
    InvalidInput(String),
    NavigationFailed(String),
}

impl BlockedDocumentReason {
    fn from_error(err: &BrowserError) -> Self {
        match err {
            BrowserError::PrivateAddress => Self::PrivateAddress,
            BrowserError::DisallowedScheme => Self::DisallowedScheme,
            BrowserError::CredentialsInUrl => Self::CredentialsInUrl,
            BrowserError::InvalidUrl(_)
            | BrowserError::MissingHost
            | BrowserError::OpaqueOrigin => Self::InvalidInput(err.to_string()),
            _ => Self::NavigationFailed(err.to_string()),
        }
    }

    fn into_error(self) -> BrowserError {
        match self {
            Self::PrivateAddress => BrowserError::PrivateAddress,
            Self::DisallowedScheme => BrowserError::DisallowedScheme,
            Self::CredentialsInUrl => BrowserError::CredentialsInUrl,
            Self::InvalidInput(msg) => BrowserError::InvalidInput(msg),
            Self::NavigationFailed(reason) => BrowserError::NavigationFailed { reason },
        }
    }
}

#[derive(Debug, Clone)]
struct BlockedDocument {
    reason: BlockedDocumentReason,
    frame_id: Option<String>,
    network_id: Option<String>,
}

#[derive(Debug, Default)]
struct NavState {
    loaded_loaders: VecDeque<String>,
    failed_loaders: BTreeMap<String, String>,
    blocked_documents: VecDeque<BlockedDocument>,
    transport_closed: bool,
}

fn take_blocked_locked(
    guard: &mut NavState,
    frame_id: Option<&str>,
    loader_id: Option<&str>,
) -> Option<BrowserError> {
    let frame_id = frame_id.filter(|s| !s.is_empty());
    let loader_id = loader_id.filter(|s| !s.is_empty());

    // 1. Exact request/loader ID match is the strongest correlation.
    if let Some(lid) = loader_id
        && let Some(pos) = guard
            .blocked_documents
            .iter()
            .position(|entry| entry.network_id.as_deref() == Some(lid))
    {
        return guard
            .blocked_documents
            .remove(pos)
            .map(|entry| entry.reason.into_error());
    }

    // 2. Match the same frame when the intercepted event carried no conflicting
    //    network/request ID (e.g., blocked before a loader ID was assigned).
    if let Some(fid) = frame_id
        && let Some(pos) = guard.blocked_documents.iter().position(|entry| {
            entry.frame_id.as_deref() == Some(fid)
                && (loader_id.is_none() || entry.network_id.is_none())
        })
    {
        return guard
            .blocked_documents
            .remove(pos)
            .map(|entry| entry.reason.into_error());
    }

    // 3. Fallback for minimal main-session Document events that omitted both
    //    frameId and networkId.
    if let Some(pos) = guard
        .blocked_documents
        .iter()
        .position(|entry| entry.frame_id.is_none() && entry.network_id.is_none())
    {
        return guard
            .blocked_documents
            .remove(pos)
            .map(|entry| entry.reason.into_error());
    }

    None
}

#[derive(Debug, Default)]
struct NavTracker {
    state: Mutex<NavState>,
    notify: Notify,
}

impl NavTracker {
    fn mark_loaded(&self, loader_id: &str) {
        if let Ok(mut guard) = self.state.lock()
            && !guard.loaded_loaders.iter().any(|id| id == loader_id)
        {
            if guard.loaded_loaders.len() >= MAX_TRACKED_LOADERS {
                guard.loaded_loaders.pop_front();
            }
            guard.loaded_loaders.push_back(loader_id.to_owned());
        }
        self.notify.notify_waiters();
    }

    fn mark_failed(&self, loader_id: &str, error_text: &str) {
        if let Ok(mut guard) = self.state.lock() {
            if guard.failed_loaders.len() >= MAX_TRACKED_LOADERS
                && let Some(first) = guard.failed_loaders.keys().next().cloned()
            {
                guard.failed_loaders.remove(&first);
            }
            guard
                .failed_loaders
                .insert(loader_id.to_owned(), error_text.to_owned());
        }
        self.notify.notify_waiters();
    }

    fn record_blocked_document(
        &self,
        err: &BrowserError,
        frame_id: Option<&str>,
        network_id: Option<&str>,
    ) {
        if let Ok(mut guard) = self.state.lock() {
            if guard.blocked_documents.len() >= MAX_TRACKED_LOADERS {
                guard.blocked_documents.pop_front();
            }
            guard.blocked_documents.push_back(BlockedDocument {
                reason: BlockedDocumentReason::from_error(err),
                frame_id: frame_id.filter(|s| !s.is_empty()).map(str::to_owned),
                network_id: network_id.filter(|s| !s.is_empty()).map(str::to_owned),
            });
        }
        self.notify.notify_waiters();
    }

    fn clear_blocked_document(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.blocked_documents.clear();
        }
    }

    fn take_blocked_document(
        &self,
        frame_id: Option<&str>,
        loader_id: Option<&str>,
    ) -> Option<BrowserError> {
        self.state
            .lock()
            .ok()
            .and_then(|mut guard| take_blocked_locked(&mut guard, frame_id, loader_id))
    }

    fn mark_closed(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.transport_closed = true;
        }
        self.notify.notify_waiters();
    }

    fn check_loader(&self, frame_id: &str, loader_id: &str) -> Option<Result<(), BrowserError>> {
        let mut guard = match self.state.lock() {
            Ok(g) => g,
            Err(_) => return Some(Err(BrowserError::Poisoned)),
        };
        if let Some(err_text) = guard.failed_loaders.remove(loader_id) {
            if let Some(blocked) = take_blocked_locked(&mut guard, Some(frame_id), Some(loader_id))
            {
                return Some(Err(blocked));
            }
            return Some(Err(BrowserError::NavigationFailed { reason: err_text }));
        }
        if guard.loaded_loaders.iter().any(|id| id == loader_id) {
            return Some(Ok(()));
        }
        if guard.transport_closed {
            return Some(Err(BrowserError::Transport("CDP pipe closed".into())));
        }
        None
    }
}

enum OutboundCdp {
    Command {
        id: u64,
        session_id: Option<String>,
        method: String,
        params: serde_json::Value,
        reply: oneshot::Sender<Result<serde_json::Value, BrowserError>>,
    },
    Internal {
        id: u64,
        session_id: Option<String>,
        method: String,
        params: serde_json::Value,
    },
}

/// Private-pipe CDP transport using NUL-delimited JSON messages over inherited
/// anonymous pipes (`--remote-debugging-pipe`), with pre-request `Fetch` SSRF
/// interception on the main page and every auto-attached child target.
pub(crate) struct PipeCdpTransport {
    next_id: Arc<AtomicU64>,
    page_session_id: String,
    tx: mpsc::UnboundedSender<OutboundCdp>,
    console: Arc<Mutex<VecDeque<BrowserConsoleEntry>>>,
    nav: Arc<NavTracker>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    child: Mutex<Option<tokio::process::Child>>,
}

impl PipeCdpTransport {
    pub(crate) async fn start<R, W>(
        reader: R,
        mut writer: W,
        child: Option<tokio::process::Child>,
        policy: BrowserPolicy,
        net: Arc<dyn Net>,
    ) -> Result<Self, BrowserError>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let next_id = Arc::new(AtomicU64::new(1));
        let (tx, mut rx) = mpsc::unbounded_channel::<OutboundCdp>();
        let console: Arc<Mutex<VecDeque<BrowserConsoleEntry>>> = Arc::default();
        let nav: Arc<NavTracker> = Arc::default();
        let main_sessions: Arc<Mutex<MainPageSessions>> = Arc::default();

        let tx_bg = tx.clone();
        let next_id_bg = Arc::clone(&next_id);
        let console_bg = Arc::clone(&console);
        let nav_bg = Arc::clone(&nav);
        let main_sessions_bg = Arc::clone(&main_sessions);

        // Single connection task owns the pipe reader/writer, pending map, and
        // `JoinSet` of in-flight Fetch URL validations; aborted and awaited on
        // `close()` or aborted on `Drop`.
        let task = tokio::spawn(async move {
            let mut buf_reader = BufReader::new(reader);
            // Kept outside `read_nul_frame` so partial bytes survive `tokio::select!`
            // cancellation when an outbound command or Fetch task completes mid-frame.
            let mut frame_buf = Vec::new();
            let mut pending: BTreeMap<
                u64,
                oneshot::Sender<Result<serde_json::Value, BrowserError>>,
            > = BTreeMap::new();
            let mut fetch_enabled_sessions: BTreeSet<String> = BTreeSet::new();
            let mut pending_child_resume: BTreeMap<u64, String> = BTreeMap::new();
            let mut fetch_tasks: JoinSet<()> = JoinSet::new();

            loop {
                tokio::select! {
                    cmd = rx.recv() => {
                        let Some(cmd) = cmd else {
                            break;
                        };
                        let (id, session_id, method, params, reply) = match cmd {
                            OutboundCdp::Command { id, session_id, method, params, reply } => {
                                (id, session_id, method, params, Some(reply))
                            }
                            OutboundCdp::Internal { id, session_id, method, params } => {
                                (id, session_id, method, params, None)
                            }
                        };
                        let payload = encode_cdp_command(id, session_id.as_deref(), &method, params);
                        if let Some(reply) = reply {
                            pending.insert(id, reply);
                        }
                        if let Err(err) = write_nul_frame(&mut writer, payload.as_bytes()).await {
                            if let Some(waiter) = pending.remove(&id) {
                                waiter.send(Err(BrowserError::Transport(err.to_string()))).ignore();
                            }
                            break;
                        }
                    }
                    frame = read_nul_frame(&mut buf_reader, &mut frame_buf, MAX_CDP_FRAME_BYTES) => {
                        match frame {
                            Ok(Some(bytes)) => {
                                if let Ok(text) = std::str::from_utf8(&bytes) {
                                    handle_cdp_frame(
                                        text,
                                        &mut pending,
                                        &console_bg,
                                        &nav_bg,
                                        &main_sessions_bg,
                                        &mut fetch_enabled_sessions,
                                        &mut pending_child_resume,
                                        &mut fetch_tasks,
                                        &tx_bg,
                                        &next_id_bg,
                                        &policy,
                                        &net,
                                    );
                                }
                            }
                            Ok(None) => break,
                            Err(err) => {
                                for (_, waiter) in std::mem::take(&mut pending) {
                                    waiter.send(Err(BrowserError::Transport(err.to_string()))).ignore();
                                }
                                break;
                            }
                        }
                    }
                    Some(_) = fetch_tasks.join_next(), if !fetch_tasks.is_empty() => {}
                }
            }
            fetch_tasks.abort_all();
            nav_bg.mark_closed();
            for (_, waiter) in pending {
                waiter
                    .send(Err(BrowserError::Transport("CDP pipe closed".into())))
                    .ignore();
            }
        });

        let mut transport = Self {
            next_id,
            page_session_id: String::new(),
            tx,
            console,
            nav,
            task: Mutex::new(Some(task)),
            child: Mutex::new(child),
        };

        let init_result = async {
            let target_id = transport.discover_or_create_page_target().await?;
            if let Ok(mut guard) = main_sessions.lock() {
                guard.set_target_id(target_id.clone());
            }
            let attach = transport
                .send_raw(
                    None,
                    "Target.attachToTarget",
                    serde_json::json!({
                        "targetId": target_id,
                        "flatten": true,
                    }),
                )
                .await?;
            let page_session_id = attach
                .get("sessionId")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    BrowserError::Transport("Target.attachToTarget returned no sessionId".into())
                })?
                .to_owned();
            if let Ok(mut guard) = main_sessions.lock() {
                guard.set_primary_session(page_session_id.clone());
            }
            transport.page_session_id = page_session_id;

            // Enable auto-attach for subframes/workers/popups so every new target
            // gets pre-request Fetch interception before running any code.
            transport
                .send_raw(
                    None,
                    "Target.setAutoAttach",
                    serde_json::json!({
                        "autoAttach": true,
                        "waitForDebuggerOnStart": true,
                        "flatten": true,
                    }),
                )
                .await?;

            // Enable pre-request Fetch interception on the page target BEFORE any navigation.
            transport
                .send(
                    "Fetch.enable",
                    serde_json::json!({
                        "patterns": [{ "urlPattern": "*", "requestStage": "Request" }],
                    }),
                )
                .await?;
            transport.send("Page.enable", serde_json::json!({})).await?;
            transport
                .send(
                    "Page.setLifecycleEventsEnabled",
                    serde_json::json!({ "enabled": true }),
                )
                .await?;
            transport
                .send("Network.enable", serde_json::json!({}))
                .await?;
            transport
                .send("Runtime.enable", serde_json::json!({}))
                .await?;
            transport.send("Log.enable", serde_json::json!({})).await?;
            Ok(())
        }
        .await;

        if let Err(err) = init_result {
            transport.close().await;
            return Err(err);
        }

        Ok(transport)
    }

    async fn discover_or_create_page_target(&self) -> Result<String, BrowserError> {
        let targets = self
            .send_raw(None, "Target.getTargets", serde_json::json!({}))
            .await?;
        if let Some(target_id) = targets
            .get("targetInfos")
            .and_then(|v| v.as_array())
            .and_then(|arr| {
                arr.iter()
                    .find(|t| t.get("type").and_then(|v| v.as_str()) == Some("page"))
                    .and_then(|t| t.get("targetId"))
                    .and_then(|v| v.as_str())
            })
        {
            return Ok(target_id.to_owned());
        }
        let created = self
            .send_raw(
                None,
                "Target.createTarget",
                serde_json::json!({ "url": "about:blank" }),
            )
            .await?;
        created
            .get("targetId")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| {
                BrowserError::Transport("Target.createTarget returned no targetId".into())
            })
    }

    async fn send_raw(
        &self,
        session_id: Option<&str>,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, BrowserError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(OutboundCdp::Command {
                id,
                session_id: session_id.map(str::to_owned),
                method: method.to_owned(),
                params,
                reply: reply_tx,
            })
            .map_err(|_| BrowserError::Transport("CDP channel closed".into()))?;
        tokio::time::timeout(CDP_TIMEOUT, reply_rx)
            .await
            .map_err(|_| BrowserError::Timeout(method.to_owned()))?
            .map_err(|_| BrowserError::Transport("CDP responder dropped".into()))?
    }
}

fn encode_cdp_command(
    id: u64,
    session_id: Option<&str>,
    method: &str,
    params: serde_json::Value,
) -> String {
    match session_id {
        Some(sid) if !sid.is_empty() => serde_json::json!({
            "id": id,
            "sessionId": sid,
            "method": method,
            "params": params,
        })
        .to_string(),
        _ => serde_json::json!({
            "id": id,
            "method": method,
            "params": params,
        })
        .to_string(),
    }
}

async fn write_nul_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    bytes: &[u8],
) -> Result<(), std::io::Error> {
    writer.write_all(bytes).await?;
    writer.write_all(&[0u8]).await?;
    writer.flush().await
}

/// Cancel-safe NUL-delimited frame reader: callers own `out` so bytes consumed
/// before a cancellation point in `tokio::select!` remain intact for the next poll.
async fn read_nul_frame<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    out: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, BrowserError> {
    loop {
        let available = reader
            .fill_buf()
            .await
            .map_err(|e| BrowserError::Transport(e.to_string()))?;
        if available.is_empty() {
            return if out.is_empty() {
                Ok(None)
            } else {
                Ok(Some(std::mem::take(out)))
            };
        }
        if let Some(pos) = available.iter().position(|&b| b == 0) {
            if max_bytes.saturating_sub(out.len()) < pos {
                out.clear();
                return Err(BrowserError::Transport(
                    "CDP frame exceeded maximum size".into(),
                ));
            }
            out.extend_from_slice(&available[..pos]);
            reader.consume(pos + 1);
            return Ok(Some(std::mem::take(out)));
        }
        let len = available.len();
        if max_bytes.saturating_sub(out.len()) < len {
            out.clear();
            return Err(BrowserError::Transport(
                "CDP frame exceeded maximum size".into(),
            ));
        }
        out.extend_from_slice(available);
        reader.consume(len);
    }
}

/// Tracks the main page target ID alongside its primary and any auto-attached
/// secondary CDP sessions. Browser-level `Target.setAutoAttach` can attach a
/// second session to an existing page target; because later-attached `Fetch`
/// interceptors run first, denials on any session attached to the main page
/// target must record into that page's blocked-document queue.
#[derive(Debug, Default)]
struct MainPageSessions {
    target_id: Option<String>,
    primary_session_id: Option<String>,
    secondary_session_ids: BTreeSet<String>,
}

impl MainPageSessions {
    fn set_target_id(&mut self, target_id: String) {
        self.target_id = Some(target_id);
    }

    fn set_primary_session(&mut self, session_id: String) {
        self.secondary_session_ids.remove(&session_id);
        self.primary_session_id = Some(session_id);
    }

    fn record_attached(&mut self, target_id: Option<&str>, session_id: &str) -> bool {
        let is_primary = self.primary_session_id.as_deref() == Some(session_id);
        if !is_primary
            && let (Some(main_tid), Some(event_tid)) = (self.target_id.as_deref(), target_id)
            && main_tid == event_tid
        {
            self.secondary_session_ids.insert(session_id.to_owned());
        }
        is_primary
    }

    fn remove_detached(&mut self, session_id: &str) {
        self.secondary_session_ids.remove(session_id);
    }

    fn is_primary(&self, session_id: Option<&str>) -> bool {
        let Some(sid) = session_id else {
            return false;
        };
        self.primary_session_id.as_deref() == Some(sid)
    }

    fn is_main_page(&self, session_id: Option<&str>) -> bool {
        let Some(sid) = session_id else {
            return false;
        };
        self.primary_session_id.as_deref() == Some(sid) || self.secondary_session_ids.contains(sid)
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_cdp_frame(
    text: &str,
    pending: &mut BTreeMap<u64, oneshot::Sender<Result<serde_json::Value, BrowserError>>>,
    console: &Mutex<VecDeque<BrowserConsoleEntry>>,
    nav: &Arc<NavTracker>,
    main_sessions: &Mutex<MainPageSessions>,
    fetch_enabled_sessions: &mut BTreeSet<String>,
    pending_child_resume: &mut BTreeMap<u64, String>,
    fetch_tasks: &mut JoinSet<()>,
    tx: &mpsc::UnboundedSender<OutboundCdp>,
    next_id: &Arc<AtomicU64>,
    policy: &BrowserPolicy,
    net: &Arc<dyn Net>,
) {
    let Ok(msg) = serde_json::from_str::<serde_json::Value>(text) else {
        return;
    };
    if let Some(id) = msg.get("id").and_then(|v| v.as_u64()) {
        if let Some(child_session_id) = pending_child_resume.remove(&id) {
            if msg.get("error").is_some() {
                tracing::warn!(
                    session_id = %child_session_id,
                    "Fetch.enable failed on auto-attached child target; leaving target paused"
                );
            } else {
                let resume_id = next_id.fetch_add(1, Ordering::Relaxed);
                tx.send(OutboundCdp::Internal {
                    id: resume_id,
                    session_id: Some(child_session_id),
                    method: "Runtime.runIfWaitingForDebugger".into(),
                    params: serde_json::json!({}),
                })
                .ignore();
            }
            return;
        }
        if let Some(waiter) = pending.remove(&id) {
            if let Some(err) = msg.get("error") {
                let message = err
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown CDP error")
                    .to_owned();
                waiter
                    .send(Err(BrowserError::CdpProtocol {
                        method: format!("id:{id}"),
                        message,
                    }))
                    .ignore();
            } else {
                let result = msg
                    .get("result")
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!({}));
                waiter.send(Ok(result)).ignore();
            }
        }
        return;
    }
    let Some(method) = msg.get("method").and_then(|v| v.as_str()) else {
        return;
    };
    let event_session_id = msg
        .get("sessionId")
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let (is_primary, is_main_page) = main_sessions
        .lock()
        .ok()
        .map(|g| {
            (
                g.is_primary(event_session_id.as_deref()),
                g.is_main_page(event_session_id.as_deref()),
            )
        })
        .unwrap_or((false, false));

    match method {
        "Fetch.requestPaused" => {
            let Some(request_id) = msg
                .pointer("/params/requestId")
                .and_then(|v| v.as_str())
                .map(str::to_owned)
            else {
                return;
            };
            let req_url = msg
                .pointer("/params/request/url")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_owned();
            let resource_type = msg
                .pointer("/params/resourceType")
                .and_then(|v| v.as_str())
                .unwrap_or("Other")
                .to_owned();
            let frame_id = msg
                .pointer("/params/frameId")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let network_id = msg
                .pointer("/params/networkId")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let policy = policy.clone();
            let net = Arc::clone(net);
            let tx = tx.clone();
            let next_id = Arc::clone(next_id);
            let nav = Arc::clone(nav);
            fetch_tasks.spawn(async move {
                let decision = validate_intercepted_request_url(
                    &req_url,
                    &resource_type,
                    &policy,
                    net.as_ref(),
                )
                .await;
                let (reply_method, reply_params) = match decision {
                    Ok(()) => (
                        "Fetch.continueRequest".to_owned(),
                        serde_json::json!({ "requestId": request_id }),
                    ),
                    Err(err) => {
                        if is_main_page && resource_type.eq_ignore_ascii_case("Document") {
                            nav.record_blocked_document(
                                &err,
                                frame_id.as_deref(),
                                network_id.as_deref(),
                            );
                        }
                        (
                            "Fetch.failRequest".to_owned(),
                            serde_json::json!({
                                "requestId": request_id,
                                "errorReason": "BlockedByClient",
                            }),
                        )
                    }
                };
                let id = next_id.fetch_add(1, Ordering::Relaxed);
                tx.send(OutboundCdp::Internal {
                    id,
                    session_id: event_session_id,
                    method: reply_method,
                    params: reply_params,
                })
                .ignore();
            });
            return;
        }
        "Target.attachedToTarget" => {
            let Some(child_session_id) = msg
                .pointer("/params/sessionId")
                .and_then(|v| v.as_str())
                .map(str::to_owned)
            else {
                return;
            };
            let waiting = msg
                .pointer("/params/waitingForDebugger")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let attached_target_id = msg
                .pointer("/params/targetInfo/targetId")
                .and_then(|v| v.as_str());
            let is_primary_child = main_sessions
                .lock()
                .ok()
                .is_some_and(|mut g| g.record_attached(attached_target_id, &child_session_id));
            if !is_primary_child && fetch_enabled_sessions.insert(child_session_id.clone()) {
                let fetch_id = next_id.fetch_add(1, Ordering::Relaxed);
                if waiting {
                    // Defer resuming the child until Chromium confirms Fetch.enable succeeded.
                    pending_child_resume.insert(fetch_id, child_session_id.clone());
                }
                tx.send(OutboundCdp::Internal {
                    id: fetch_id,
                    session_id: Some(child_session_id),
                    method: "Fetch.enable".into(),
                    params: serde_json::json!({
                        "patterns": [{ "urlPattern": "*", "requestStage": "Request" }],
                    }),
                })
                .ignore();
            }
            return;
        }
        "Target.detachedFromTarget" => {
            let Some(detached_session_id) = msg
                .pointer("/params/sessionId")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            else {
                return;
            };
            fetch_enabled_sessions.remove(detached_session_id);
            pending_child_resume.retain(|_, sid| sid != detached_session_id);
            if let Ok(mut guard) = main_sessions.lock() {
                guard.remove_detached(detached_session_id);
            }
            return;
        }
        "Page.lifecycleEvent" => {
            let name = msg
                .pointer("/params/name")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            if is_primary
                && name == "load"
                && let Some(loader_id) = msg.pointer("/params/loaderId").and_then(|v| v.as_str())
                && !loader_id.is_empty()
            {
                nav.mark_loaded(loader_id);
            }
            return;
        }
        "Network.loadingFailed" => {
            if is_primary
                && let Some(request_id) = msg.pointer("/params/requestId").and_then(|v| v.as_str())
                && !request_id.is_empty()
            {
                let error_text = msg
                    .pointer("/params/errorText")
                    .and_then(|v| v.as_str())
                    .unwrap_or("navigation failed");
                nav.mark_failed(request_id, error_text);
            }
            return;
        }
        _ => {}
    }

    let entry = match method {
        "Runtime.consoleAPICalled" => {
            let level = msg
                .pointer("/params/type")
                .and_then(|v| v.as_str())
                .unwrap_or("log")
                .to_owned();
            let message = msg
                .pointer("/params/args")
                .and_then(|v| v.as_array())
                .map(|args| {
                    args.iter()
                        .filter_map(|a| {
                            a.get("value")
                                .and_then(|v| {
                                    v.as_str()
                                        .map(str::to_owned)
                                        .or_else(|| Some(v.to_string()))
                                })
                                .or_else(|| {
                                    a.get("description")
                                        .and_then(|v| v.as_str())
                                        .map(str::to_owned)
                                })
                        })
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            Some(BrowserConsoleEntry {
                level,
                message: truncate_chars(&message, MAX_CONSOLE_MESSAGE).0,
            })
        }
        "Log.entryAdded" => {
            let level = msg
                .pointer("/params/entry/level")
                .and_then(|v| v.as_str())
                .unwrap_or("info")
                .to_owned();
            let message = msg
                .pointer("/params/entry/text")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            Some(BrowserConsoleEntry {
                level,
                message: truncate_chars(message, MAX_CONSOLE_MESSAGE).0,
            })
        }
        _ => None,
    };
    if let Some(entry) = entry
        && let Ok(mut guard) = console.lock()
    {
        if guard.len() >= MAX_CONSOLE_ENTRIES {
            guard.pop_front();
        }
        guard.push_back(entry);
    }
}

impl CdpTransport for PipeCdpTransport {
    fn send<'a>(
        &'a self,
        method: &'a str,
        params: serde_json::Value,
    ) -> BrowserFuture<'a, Result<serde_json::Value, BrowserError>> {
        let method_owned = method.to_owned();
        Box::pin(async move {
            self.send_raw(Some(&self.page_session_id), &method_owned, params)
                .await
        })
    }

    fn wait_for_navigation<'a>(
        &'a self,
        frame_id: &'a str,
        loader_id: &'a str,
    ) -> BrowserFuture<'a, Result<(), BrowserError>> {
        let frame_id = frame_id.to_owned();
        let loader_id = loader_id.to_owned();
        Box::pin(async move {
            tokio::time::timeout(CDP_TIMEOUT, async {
                loop {
                    let notified = self.nav.notify.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    if let Some(result) = self.nav.check_loader(&frame_id, &loader_id) {
                        return result;
                    }
                    notified.await;
                }
            })
            .await
            .map_err(|_| BrowserError::Timeout("Page.lifecycleEvent(load)".into()))?
        })
    }

    fn clear_blocked_document_error(&self) {
        self.nav.clear_blocked_document();
    }

    fn take_blocked_document_error(
        &self,
        frame_id: Option<&str>,
        loader_id: Option<&str>,
    ) -> Option<BrowserError> {
        self.nav.take_blocked_document(frame_id, loader_id)
    }

    fn console_entries(&self) -> Vec<BrowserConsoleEntry> {
        self.console
            .lock()
            .map(|guard| guard.iter().cloned().collect())
            .unwrap_or_default()
    }

    fn close<'a>(&'a self) -> BrowserFuture<'a, ()> {
        Box::pin(async move {
            let task = self.task.lock().ok().and_then(|mut g| g.take());
            if let Some(handle) = task {
                handle.abort();
                handle.await.ignore();
            }
            let child = self.child.lock().ok().and_then(|mut g| g.take());
            if let Some(mut child) = child {
                child.start_kill().ignore();
                child.wait().await.ignore();
            }
        })
    }
}

impl Drop for PipeCdpTransport {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.task.lock()
            && let Some(handle) = guard.take()
        {
            // Explicitly abort the background pipe loop when dropped synchronously.
            handle.abort();
        }
        if let Ok(mut guard) = self.child.lock()
            && let Some(mut child) = guard.take()
        {
            child.start_kill().ignore();
        }
    }
}

#[derive(Debug, Default)]
struct SessionGateState {
    stopped: Option<(BrowserStopReason, String)>,
}

/// One live isolated browser session. Dropping it deletes its isolated profile.
pub struct BrowserSession {
    pub id: String,
    /// Held for its `Drop`, which deletes the private profile directory.
    _profile: IsolatedProfile,
    transport: Arc<dyn CdpTransport>,
    gate: Mutex<SessionGateState>,
}

impl BrowserSession {
    #[cfg(test)]
    pub(crate) fn profile_path(&self) -> PathBuf {
        self._profile.path().to_path_buf()
    }

    fn stopped(&self) -> Result<Option<(BrowserStopReason, String)>, BrowserError> {
        self.gate
            .lock()
            .map(|g| g.stopped.clone())
            .map_err(|_| BrowserError::Poisoned)
    }

    fn set_stopped(&self, stop: Option<(BrowserStopReason, String)>) -> Result<(), BrowserError> {
        let mut guard = self.gate.lock().map_err(|_| BrowserError::Poisoned)?;
        guard.stopped = stop;
        Ok(())
    }
}

/// Gateway-owned manager for isolated browser sessions (`INT-082`, `INT-026`).
pub struct BrowserManager {
    profile_root: PathBuf,
    policy: BrowserPolicy,
    launcher: Arc<dyn BrowserLauncher>,
    secret_broker: Option<Arc<dyn BrowserSecretBroker>>,
    sessions: Mutex<BTreeMap<String, Arc<BrowserSession>>>,
}

impl BrowserManager {
    /// Production manager using real Chromium discovery, strict public-only SSRF
    /// policy, and isolated profiles under `<data_dir>/browser-profiles`.
    pub fn new(data_dir: &Path) -> Self {
        Self {
            profile_root: data_dir.join("browser-profiles"),
            policy: BrowserPolicy::default(),
            launcher: Arc::new(ChromiumLauncher),
            secret_broker: None,
            sessions: Mutex::new(BTreeMap::new()),
        }
    }

    /// Construct a manager with an injected launcher, policy, and optional secret broker.
    #[cfg(test)]
    pub fn with_parts(
        profile_root: PathBuf,
        policy: BrowserPolicy,
        launcher: Arc<dyn BrowserLauncher>,
        secret_broker: Option<Arc<dyn BrowserSecretBroker>>,
    ) -> Self {
        Self {
            profile_root,
            policy,
            launcher,
            secret_broker,
            sessions: Mutex::new(BTreeMap::new()),
        }
    }

    /// Execute one authorized [`BrowserRequest`] from an extension host call.
    pub async fn handle(
        &self,
        request: BrowserRequest,
        net: Arc<dyn Net>,
        use_for: Option<&a206_broker::UseFor>,
    ) -> Result<HostReply, HostFailure> {
        self.dispatch(request, net, use_for)
            .await
            .map(HostReply::Browser)
            .map_err(|err| err.to_host_failure())
    }

    async fn dispatch(
        &self,
        request: BrowserRequest,
        net: Arc<dyn Net>,
        use_for: Option<&a206_broker::UseFor>,
    ) -> Result<BrowserReply, BrowserError> {
        match request {
            BrowserRequest::OpenSession => self.open_session(net).await,
            BrowserRequest::OpenAndNavigate { url } => self.open_and_navigate(&url, net).await,
            BrowserRequest::Navigate { session_id, url } => {
                self.navigate(&session_id, &url, net.as_ref()).await
            }
            BrowserRequest::Snapshot {
                session_id,
                max_chars,
            } => self.snapshot(&session_id, max_chars, net.as_ref()).await,
            BrowserRequest::Click {
                session_id,
                selector,
            } => self.click(&session_id, &selector, net.as_ref()).await,
            BrowserRequest::Type {
                session_id,
                selector,
                text,
                clear_first,
            } => {
                self.type_text(&session_id, &selector, &text, clear_first, net.as_ref())
                    .await
            }
            BrowserRequest::FillSecret {
                session_id,
                origin,
                selector,
                credential_name,
            } => {
                self.fill_secret(
                    &session_id,
                    &origin,
                    &selector,
                    &credential_name,
                    net.as_ref(),
                    use_for,
                )
                .await
            }
            BrowserRequest::Screenshot {
                session_id,
                full_page,
            } => self.screenshot(&session_id, full_page).await,
            BrowserRequest::ConsoleLogs {
                session_id,
                max_entries,
            } => self.console_logs(&session_id, max_entries),
            BrowserRequest::CloseSession { session_id } => self.close_session(&session_id).await,
        }
    }

    fn get_session(&self, session_id: &str) -> Result<Arc<BrowserSession>, BrowserError> {
        let guard = self.sessions.lock().map_err(|_| BrowserError::Poisoned)?;
        guard
            .get(session_id)
            .cloned()
            .ok_or_else(|| BrowserError::SessionNotFound(session_id.to_owned()))
    }

    #[cfg(test)]
    pub(crate) fn session_profile_path(&self, session_id: &str) -> Option<PathBuf> {
        self.sessions
            .lock()
            .ok()?
            .get(session_id)
            .map(|s| s.profile_path())
    }

    #[cfg(test)]
    pub(crate) fn session_count(&self) -> usize {
        self.sessions.lock().map(|g| g.len()).unwrap_or(0)
    }

    fn check_session_capacity(&self) -> Result<(), BrowserError> {
        let guard = self.sessions.lock().map_err(|_| BrowserError::Poisoned)?;
        if guard.len() >= MAX_SESSIONS {
            return Err(BrowserError::TooManySessions);
        }
        Ok(())
    }

    async fn create_unregistered_session(
        &self,
        net: Arc<dyn Net>,
    ) -> Result<Arc<BrowserSession>, BrowserError> {
        self.check_session_capacity()?;
        let profile = IsolatedProfile::create(&self.profile_root)?;
        let transport = self
            .launcher
            .launch(profile.path(), &self.policy, net)
            .await?;
        let session_id = format!("br-{}", uuid::Uuid::new_v4().simple());
        Ok(Arc::new(BrowserSession {
            id: session_id,
            _profile: profile,
            transport,
            gate: Mutex::new(SessionGateState::default()),
        }))
    }

    async fn register_session(&self, session: &Arc<BrowserSession>) -> Result<(), BrowserError> {
        // Never hold the std lock across an await: decide first, close after.
        let full = {
            let mut guard = self.sessions.lock().map_err(|_| BrowserError::Poisoned)?;
            if guard.len() >= MAX_SESSIONS {
                true
            } else {
                guard.insert(session.id.clone(), Arc::clone(session));
                false
            }
        };
        if full {
            session.transport.close().await;
            return Err(BrowserError::TooManySessions);
        }
        Ok(())
    }

    async fn open_session(&self, net: Arc<dyn Net>) -> Result<BrowserReply, BrowserError> {
        let session = self.create_unregistered_session(net).await?;
        self.register_session(&session).await?;
        Ok(BrowserReply::SessionOpened(BrowserSessionInfo {
            session_id: session.id.clone(),
            isolated_profile: true,
        }))
    }

    /// Atomically open a new session and navigate to `raw_url`. The session is
    /// only registered in `self.sessions` after navigation succeeds; any error
    /// or cancellation drops the new process and profile without consuming a slot.
    async fn open_and_navigate(
        &self,
        raw_url: &str,
        net: Arc<dyn Net>,
    ) -> Result<BrowserReply, BrowserError> {
        let validated = validate_navigation_url(raw_url, &self.policy, net.as_ref()).await?;
        let session = self.create_unregistered_session(Arc::clone(&net)).await?;
        match self
            .navigate_session(&session, validated, net.as_ref())
            .await
        {
            Ok(nav) => {
                self.register_session(&session).await?;
                Ok(BrowserReply::Navigated(nav))
            }
            Err(err) => {
                session.transport.close().await;
                drop(session);
                Err(err)
            }
        }
    }

    async fn navigate(
        &self,
        session_id: &str,
        raw_url: &str,
        net: &dyn Net,
    ) -> Result<BrowserReply, BrowserError> {
        let validated = validate_navigation_url(raw_url, &self.policy, net).await?;
        let session = self.get_session(session_id)?;
        let nav = self.navigate_session(&session, validated, net).await?;
        Ok(BrowserReply::Navigated(nav))
    }

    async fn navigate_session(
        &self,
        session: &BrowserSession,
        validated: ValidatedUrl,
        net: &dyn Net,
    ) -> Result<BrowserNavigation, BrowserError> {
        session.transport.clear_blocked_document_error();
        let nav_reply = session
            .transport
            .send(
                "Page.navigate",
                serde_json::json!({ "url": validated.url.as_str() }),
            )
            .await?;

        // CDP reports navigation failures (connection refused, DNS error,
        // blocked request, etc.) via `errorText` in a normal result payload.
        if let Some(error_text) = nav_reply
            .get("errorText")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            let frame_id = nav_reply.get("frameId").and_then(|v| v.as_str());
            let loader_id = nav_reply.get("loaderId").and_then(|v| v.as_str());
            if let Some(blocked) = session
                .transport
                .take_blocked_document_error(frame_id, loader_id)
            {
                return Err(blocked);
            }
            return Err(BrowserError::NavigationFailed {
                reason: error_text.to_owned(),
            });
        }

        // Cross-document navigations return `loaderId`; wait for that loader's
        // readiness before inspecting. Same-document navigations omit `loaderId`.
        if let Some(loader_id) = nav_reply
            .get("loaderId")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            let frame_id = nav_reply
                .get("frameId")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            session
                .transport
                .wait_for_navigation(frame_id, loader_id)
                .await?;
        }

        let inspected = inspect_page(session.transport.as_ref(), DEFAULT_SNAPSHOT_CHARS).await?;
        if inspected.url.is_empty() || inspected.url == "about:blank" {
            return Err(BrowserError::NavigationFailed {
                reason: "navigation did not leave about:blank".into(),
            });
        }

        // Defense-in-depth: re-validate the landed URL even after pre-request interception.
        let final_validated = validate_navigation_url(&inspected.url, &self.policy, net).await?;
        let stop = detect_stop_reason(&PageSignals {
            url: final_validated.url.as_str(),
            title: &inspected.title,
            text: &inspected.text,
            markers: &inspected.markers,
        });
        session.set_stopped(stop.clone())?;
        let (stop_reason, stop_detail) = match stop {
            Some((r, d)) => (Some(r), Some(d)),
            None => (None, None),
        };
        Ok(BrowserNavigation {
            session_id: session.id.clone(),
            url: final_validated.url.into(),
            origin: final_validated.origin,
            title: inspected.title,
            stop_reason,
            stop_detail,
        })
    }

    async fn snapshot(
        &self,
        session_id: &str,
        max_chars: Option<u32>,
        net: &dyn Net,
    ) -> Result<BrowserReply, BrowserError> {
        let session = self.get_session(session_id)?;
        let limit = max_chars
            .map(|n| (n as usize).clamp(256, MAX_SNAPSHOT_CHARS))
            .unwrap_or(DEFAULT_SNAPSHOT_CHARS);
        let inspected = inspect_page(session.transport.as_ref(), limit).await?;
        let origin = if inspected.url.is_empty() || inspected.url == "about:blank" {
            String::new()
        } else {
            validate_navigation_url(&inspected.url, &self.policy, net)
                .await?
                .origin
        };
        let stop = detect_stop_reason(&PageSignals {
            url: &inspected.url,
            title: &inspected.title,
            text: &inspected.text,
            markers: &inspected.markers,
        });
        session.set_stopped(stop.clone())?;
        let (stop_reason, stop_detail) = match stop {
            Some((r, d)) => (Some(r), Some(d)),
            None => (None, None),
        };
        let (text, truncated_local) = truncate_chars(&inspected.text, limit);
        Ok(BrowserReply::Snapshot(BrowserSnapshot {
            session_id: session.id.clone(),
            url: inspected.url,
            origin,
            title: inspected.title,
            text,
            truncated: inspected.truncated || truncated_local,
            interactive_elements: inspected.elements.into_iter().take(MAX_ELEMENTS).collect(),
            stop_reason,
            stop_detail,
        }))
    }

    async fn click(
        &self,
        session_id: &str,
        selector: &str,
        net: &dyn Net,
    ) -> Result<BrowserReply, BrowserError> {
        validate_selector(selector)?;
        let session = self.get_session(session_id)?;
        // Re-inspect live page right before clicking so dynamically rendered
        // checkout forms or CAPTCHAs cannot be acted upon using stale gate state.
        ensure_live_page_not_halted(&session, &self.policy, net).await?;

        let expr = click_element_script(selector)?;
        let value = eval_json(session.transport.as_ref(), &expr).await?;
        check_click_result(&value)?;

        let inspected = inspect_page(session.transport.as_ref(), 4096).await?;
        let stop = detect_stop_reason(&PageSignals {
            url: &inspected.url,
            title: &inspected.title,
            text: &inspected.text,
            markers: &inspected.markers,
        });
        session.set_stopped(stop.clone())?;
        let (stop_reason, stop_detail) = match stop {
            Some((r, d)) => (Some(r), Some(d)),
            None => (None, None),
        };
        Ok(BrowserReply::Acted(BrowserActionResult {
            session_id: session.id.clone(),
            url: inspected.url,
            origin: inspected.origin,
            title: inspected.title,
            detail: format!("clicked `{selector}`"),
            stop_reason,
            stop_detail,
        }))
    }

    async fn type_text(
        &self,
        session_id: &str,
        selector: &str,
        text: &str,
        clear_first: bool,
        net: &dyn Net,
    ) -> Result<BrowserReply, BrowserError> {
        validate_selector(selector)?;
        if text.len() > MAX_TYPE_LEN {
            return Err(BrowserError::InvalidInput(format!(
                "text exceeds {MAX_TYPE_LEN} bytes"
            )));
        }
        let session = self.get_session(session_id)?;
        ensure_live_page_not_halted(&session, &self.policy, net).await?;
        focus_input_element(session.transport.as_ref(), selector, clear_first).await?;
        session
            .transport
            .send("Input.insertText", serde_json::json!({ "text": text }))
            .await?;
        let page = read_location(session.transport.as_ref()).await?;
        Ok(BrowserReply::Acted(BrowserActionResult {
            session_id: session.id.clone(),
            url: page.url,
            origin: page.origin,
            title: page.title,
            detail: format!(
                "typed {} character(s) into `{selector}`",
                text.chars().count()
            ),
            stop_reason: None,
            stop_detail: None,
        }))
    }

    /// Exact-origin brokered vault injection (`INT-082`).
    /// Secret values stay inside the gateway host in [`Zeroizing<String>`] and
    /// are injected via CDP `Input.insertText` without ever being returned,
    /// echoed from DOM attributes, or logged.
    async fn fill_secret(
        &self,
        session_id: &str,
        requested_origin: &str,
        selector: &str,
        credential_name: &str,
        net: &dyn Net,
        use_for: Option<&a206_broker::UseFor>,
    ) -> Result<BrowserReply, BrowserError> {
        let expected_origin = validate_exact_origin(requested_origin)?;
        validate_selector(selector)?;
        if credential_name.trim().is_empty() || credential_name.len() > 128 {
            return Err(BrowserError::InvalidInput(
                "credential_name must be 1 to 128 characters".into(),
            ));
        }
        let session = self.get_session(session_id)?;
        ensure_live_page_not_halted(&session, &self.policy, net).await?;

        // Query live origin directly from the page rather than trusting cached metadata.
        let page = read_location(session.transport.as_ref()).await?;
        if page.origin != expected_origin {
            return Err(BrowserError::OriginMismatch {
                expected: expected_origin,
                actual: page.origin,
            });
        }

        // Fail closed when no authenticated exact-origin secret broker is present.
        let Some(broker) = &self.secret_broker else {
            return Err(BrowserError::SecretBrokerUnavailable);
        };
        let secret = broker
            .resolve_for_origin(credential_name, &expected_origin, use_for)
            .await?;

        // Focus & clear target input (verifying visibility, editability, and
        // active focus) without ever reading back its value.
        focus_input_element(session.transport.as_ref(), selector, true).await?;
        // Inject via Input.insertText so the secret never appears in JS source/eval frames.
        session
            .transport
            .send(
                "Input.insertText",
                serde_json::json!({ "text": secret.as_str() }),
            )
            .await?;
        drop(secret);

        Ok(BrowserReply::Acted(BrowserActionResult {
            session_id: session.id.clone(),
            url: page.url,
            origin: page.origin,
            title: page.title,
            detail: format!(
                "injected brokered credential `{credential_name}` into `{selector}` for exact origin `{expected_origin}`"
            ),
            stop_reason: None,
            stop_detail: None,
        }))
    }

    async fn screenshot(
        &self,
        session_id: &str,
        full_page: bool,
    ) -> Result<BrowserReply, BrowserError> {
        let session = self.get_session(session_id)?;
        let result = session
            .transport
            .send(
                "Page.captureScreenshot",
                serde_json::json!({
                    "format": "png",
                    "captureBeyondViewport": full_page,
                }),
            )
            .await?;
        let encoded = result
            .get("data")
            .and_then(|v| v.as_str())
            .ok_or_else(|| BrowserError::Transport("missing screenshot data".into()))?;
        let mut bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .map_err(|e| BrowserError::Transport(format!("invalid screenshot base64: {e}")))?;
        let truncated = bytes.len() > MAX_SCREENSHOT_BYTES;
        if truncated {
            bytes.truncate(MAX_SCREENSHOT_BYTES);
        }
        Ok(BrowserReply::Screenshot(BrowserScreenshot {
            session_id: session.id.clone(),
            mime_type: "image/png".into(),
            bytes: bytes.into(),
            truncated,
        }))
    }

    fn console_logs(
        &self,
        session_id: &str,
        max_entries: Option<u32>,
    ) -> Result<BrowserReply, BrowserError> {
        let session = self.get_session(session_id)?;
        let limit = max_entries
            .map(|n| (n as usize).clamp(1, MAX_CONSOLE_ENTRIES))
            .unwrap_or(DEFAULT_CONSOLE_ENTRIES);
        let mut entries = session.transport.console_entries();
        let truncated = entries.len() > limit;
        if truncated {
            let keep_from = entries.len() - limit;
            entries = entries.split_off(keep_from);
        }
        Ok(BrowserReply::ConsoleLogs(BrowserConsoleLogs {
            session_id: session.id.clone(),
            entries,
            truncated,
        }))
    }

    async fn close_session(&self, session_id: &str) -> Result<BrowserReply, BrowserError> {
        let session = {
            let mut guard = self.sessions.lock().map_err(|_| BrowserError::Poisoned)?;
            guard
                .remove(session_id)
                .ok_or_else(|| BrowserError::SessionNotFound(session_id.to_owned()))?
        };
        session.transport.close().await;
        // Dropping `session` drops `IsolatedProfile` and removes its mode-0700 directory.
        drop(session);
        Ok(BrowserReply::SessionClosed {
            session_id: session_id.to_owned(),
        })
    }
}

fn validate_selector(selector: &str) -> Result<(), BrowserError> {
    let trimmed = selector.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SELECTOR_LEN {
        return Err(BrowserError::InvalidInput(format!(
            "selector must be 1 to {MAX_SELECTOR_LEN} bytes"
        )));
    }
    if selector_targets_captcha(trimmed) {
        return Err(BrowserError::CaptchaSelectorRefused);
    }
    Ok(())
}

fn ensure_not_halted(session: &BrowserSession) -> Result<(), BrowserError> {
    if let Some((reason, detail)) = session.stopped()? {
        return Err(BrowserError::HaltedOnGate {
            reason: reason.as_str(),
            detail,
        });
    }
    Ok(())
}

/// Check both cached halt state and the current live page before executing any
/// interactive action (`click`, `type_text`, `fill_secret`).
async fn ensure_live_page_not_halted(
    session: &BrowserSession,
    policy: &BrowserPolicy,
    net: &dyn Net,
) -> Result<PageInspection, BrowserError> {
    ensure_not_halted(session)?;
    let inspected = inspect_page(session.transport.as_ref(), 4096).await?;
    if !inspected.url.is_empty() && inspected.url != "about:blank" {
        validate_navigation_url(&inspected.url, policy, net).await?;
    }
    let stop = detect_stop_reason(&PageSignals {
        url: &inspected.url,
        title: &inspected.title,
        text: &inspected.text,
        markers: &inspected.markers,
    });
    if let Some((reason, detail)) = stop {
        session.set_stopped(Some((reason, detail.clone())))?;
        return Err(BrowserError::HaltedOnGate {
            reason: reason.as_str(),
            detail,
        });
    }
    Ok(inspected)
}

struct PageLocation {
    url: String,
    origin: String,
    title: String,
}

struct PageInspection {
    url: String,
    origin: String,
    title: String,
    text: String,
    truncated: bool,
    markers: Vec<String>,
    elements: Vec<BrowserElement>,
}

/// Shared JS visibility + disabled checks embedded in page interaction scripts.
const JS_CONTROL_HELPERS: &str = r#"
const isVisible = (el) => {
    if (!el || !el.isConnected) return false;
    if (el.closest('[hidden], [inert]')) return false;
    const style = window.getComputedStyle(el);
    if (!style || style.display === 'none' || style.visibility === 'hidden' || style.visibility === 'collapse') {
        return false;
    }
    const rect = el.getBoundingClientRect();
    return el.getClientRects().length > 0 && (rect.width > 0 || rect.height > 0);
};
const isDisabled = (el) => {
    if (!el) return true;
    return Boolean(el.disabled)
        || (typeof el.matches === 'function' && el.matches(':disabled'))
        || el.getAttribute('aria-disabled') === 'true';
};
const deepActiveElement = () => {
    let active = document.activeElement;
    while (active && active.shadowRoot && active.shadowRoot.activeElement) {
        active = active.shadowRoot.activeElement;
    }
    return active;
};
"#;

/// Build the JS evaluation script for clicking the first visible enabled control
/// matching `selector`.
pub(crate) fn click_element_script(selector: &str) -> Result<String, BrowserError> {
    let sel_json =
        serde_json::to_string(selector).map_err(|e| BrowserError::InvalidInput(e.to_string()))?;
    Ok(format!(
        r#"(() => {{
            {JS_CONTROL_HELPERS}
            const matches = Array.from(document.querySelectorAll({sel_json}));
            if (matches.length === 0) return {{ status: 'not_found', found: false }};
            const el = matches.find(isVisible);
            if (!el) return {{ status: 'not_visible', found: false, reason: 'matching elements are hidden' }};
            if (isDisabled(el)) return {{ status: 'disabled', found: false, reason: 'matching element is disabled' }};
            el.scrollIntoView({{ block: 'center' }});
            el.click();
            return {{ status: 'ok', found: true, url: String(location.href || ''), origin: String(location.origin || ''), title: String(document.title || '') }};
        }})()"#
    ))
}

fn check_click_result(value: &serde_json::Value) -> Result<(), BrowserError> {
    match value.get("status").and_then(|v| v.as_str()) {
        Some("ok") => Ok(()),
        Some("not_found") => Err(BrowserError::ElementNotFound),
        Some(other) => {
            let reason = value
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or(other);
            Err(BrowserError::ElementNotInteractable(reason.to_owned()))
        }
        None => {
            if value.get("found").and_then(|v| v.as_bool()) == Some(true) {
                Ok(())
            } else {
                Err(BrowserError::ElementNotFound)
            }
        }
    }
}

/// Build the JS evaluation script for verifying visibility, editability, and
/// active focus before clearing or typing into `selector`.
pub(crate) fn focus_input_script(
    selector: &str,
    clear_first: bool,
) -> Result<String, BrowserError> {
    let sel_json =
        serde_json::to_string(selector).map_err(|e| BrowserError::InvalidInput(e.to_string()))?;
    let clear_js = if clear_first {
        "if ('value' in el) el.value = ''; else if (el.isContentEditable) el.textContent = '';"
    } else {
        ""
    };
    Ok(format!(
        r#"(() => {{
            {JS_CONTROL_HELPERS}
            const NON_TEXT_INPUTS = new Set(['hidden','button','submit','reset','image','checkbox','radio','file','range','color']);
            const isEditable = (el) => {{
                const tag = el.tagName ? el.tagName.toLowerCase() : '';
                if (el.isContentEditable) return true;
                if (tag === 'textarea') return true;
                if (tag === 'input') {{
                    const type = (el.getAttribute('type') || 'text').toLowerCase();
                    return !NON_TEXT_INPUTS.has(type);
                }}
                return false;
            }};
            const matches = Array.from(document.querySelectorAll({sel_json}));
            if (matches.length === 0) return {{ status: 'not_found', found: false, focused: false }};
            const el = matches.find(isVisible);
            if (!el) return {{ status: 'not_visible', found: false, focused: false, reason: 'matching elements are hidden' }};
            if (isDisabled(el)) return {{ status: 'disabled', found: false, focused: false, reason: 'target input is disabled' }};
            if (Boolean(el.readOnly) || el.getAttribute('aria-readonly') === 'true') {{
                return {{ status: 'readonly', found: false, focused: false, reason: 'target input is read-only' }};
            }}
            if (!isEditable(el)) {{
                return {{ status: 'not_editable', found: false, focused: false, reason: 'target element is not an editable input' }};
            }}
            el.scrollIntoView({{ block: 'center' }});
            el.focus();
            if (deepActiveElement() !== el) {{
                return {{ status: 'not_focused', found: false, focused: false, reason: 'target input did not receive focus' }};
            }}
            {clear_js}
            return {{ status: 'ok', found: true, focused: true }};
        }})()"#
    ))
}

async fn eval_json(
    transport: &dyn CdpTransport,
    expression: &str,
) -> Result<serde_json::Value, BrowserError> {
    let reply = transport
        .send(
            "Runtime.evaluate",
            serde_json::json!({
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": false,
            }),
        )
        .await?;
    if let Some(exc) = reply.get("exceptionDetails") {
        let msg = exc
            .pointer("/exception/description")
            .or_else(|| exc.get("text"))
            .and_then(|v| v.as_str())
            .unwrap_or("page evaluation exception")
            .to_owned();
        return Err(BrowserError::CdpProtocol {
            method: "Runtime.evaluate".into(),
            message: msg,
        });
    }
    Ok(reply
        .pointer("/result/value")
        .cloned()
        .unwrap_or(serde_json::Value::Null))
}

async fn read_location(transport: &dyn CdpTransport) -> Result<PageLocation, BrowserError> {
    let value = eval_json(
        transport,
        "({ url: String(location.href || ''), origin: String(location.origin || ''), title: String(document.title || '') })",
    )
    .await?;
    Ok(PageLocation {
        url: value
            .get("url")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned(),
        origin: value
            .get("origin")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned(),
        title: value
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned(),
    })
}

async fn focus_input_element(
    transport: &dyn CdpTransport,
    selector: &str,
    clear_first: bool,
) -> Result<(), BrowserError> {
    let expr = focus_input_script(selector, clear_first)?;
    let value = eval_json(transport, &expr).await?;
    match value.get("status").and_then(|v| v.as_str()) {
        Some("ok") => {
            if value.get("focused").and_then(|v| v.as_bool()) != Some(true) {
                return Err(BrowserError::ElementNotInteractable(
                    "target input did not confirm focus".into(),
                ));
            }
            Ok(())
        }
        Some("not_found") => Err(BrowserError::ElementNotFound),
        Some(other) => {
            let reason = value
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or(other);
            Err(BrowserError::ElementNotInteractable(reason.to_owned()))
        }
        None => Err(BrowserError::ElementNotInteractable(
            "target input did not confirm focus".into(),
        )),
    }
}

/// Escape an identifier per W3C CSSOM `CSS.escape()` so arbitrary HTML `id` or
/// tag values containing CSS punctuation round-trip cleanly in selectors.
pub(crate) fn escape_css_ident(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let chars: Vec<char> = value.chars().collect();
    let len = chars.len();
    let first = chars.first().copied();
    for (i, &ch) in chars.iter().enumerate() {
        let cp = ch as u32;
        if cp == 0x0000 {
            out.push('\u{FFFD}');
        } else if (0x0001..=0x001F).contains(&cp)
            || cp == 0x007F
            || (i == 0 && ch.is_ascii_digit())
            || (i == 1 && ch.is_ascii_digit() && first == Some('-'))
        {
            out.push_str(&format!("\\{cp:x} "));
        } else if i == 0 && len == 1 && ch == '-' {
            out.push_str("\\-");
        } else if cp >= 0x0080 || ch == '-' || ch == '_' || ch.is_ascii_alphanumeric() {
            out.push(ch);
        } else {
            out.push('\\');
            out.push(ch);
        }
    }
    out
}

/// Escape a string literal for a double-quoted CSS attribute selector `[name="..."]`.
pub(crate) fn escape_css_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        let cp = ch as u32;
        match ch {
            '\0' => out.push('\u{FFFD}'),
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ if (0x0001..=0x001F).contains(&cp) || cp == 0x007F => {
                out.push_str(&format!("\\{cp:x} "));
            }
            c => out.push(c),
        }
    }
    out
}

/// One node along a DOM ancestry chain from document root (or nearest unique
/// `#id` ancestor) down to an interactive element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DomPathStep {
    pub tag: String,
    pub id: String,
    pub id_unique: bool,
    pub nth_of_type: usize,
    pub same_tag_count: usize,
}

/// Structured DOM facts for one interactive element, used to emit a unique,
/// properly escaped CSS selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DomElementInfo {
    pub tag: String,
    pub id: String,
    pub id_unique: bool,
    pub name: String,
    pub name_unique: bool,
    pub path: Vec<DomPathStep>,
}

/// Build an escaped CSS selector that uniquely targets the element described by
/// `info`, falling back to a position-qualified DOM path (`> tag:nth-of-type(k)`)
/// whenever `id` and `name` are absent or ambiguous.
pub(crate) fn build_element_selector(info: &DomElementInfo) -> String {
    if !info.id.is_empty() && info.id_unique {
        return format!("#{}", escape_css_ident(&info.id));
    }
    if !info.name.is_empty() && info.name_unique {
        return format!(
            "{}[name=\"{}\"]",
            escape_css_ident(&info.tag),
            escape_css_string(&info.name)
        );
    }
    if info.path.is_empty() {
        return escape_css_ident(&info.tag);
    }
    let mut parts = Vec::with_capacity(info.path.len());
    for (idx, step) in info.path.iter().enumerate() {
        if idx == 0 && !step.id.is_empty() && step.id_unique {
            parts.push(format!("#{}", escape_css_ident(&step.id)));
        } else if step.same_tag_count > 1 {
            parts.push(format!(
                "{}:nth-of-type({})",
                escape_css_ident(&step.tag),
                step.nth_of_type.max(1)
            ));
        } else {
            parts.push(escape_css_ident(&step.tag));
        }
    }
    parts.join(" > ")
}

/// Build the JS evaluation script for `inspect_page`.
pub(crate) fn inspect_page_script(max_chars: usize) -> String {
    format!(
        r#"(() => {{
            {JS_CONTROL_HELPERS}
            const cssEscape = (v) => {{
                if (typeof CSS !== 'undefined' && typeof CSS.escape === 'function') {{
                    return CSS.escape(v);
                }}
                return String(v).replace(/[^a-zA-Z0-9_-]/g, '\\$&');
            }};
            const escapeAttr = (v) => String(v)
                .replace(/\\/g, '\\\\')
                .replace(/"/g, '\\"')
                .replace(/\n/g, '\\a ')
                .replace(/\r/g, '\\d ');
            const isUnique = (sel, el) => {{
                try {{
                    const m = document.querySelectorAll(sel);
                    return m.length === 1 && m[0] === el;
                }} catch (_) {{
                    return false;
                }}
            }};
            const buildPath = (el) => {{
                const steps = [];
                let cur = el;
                while (cur && cur.nodeType === 1) {{
                    const tag = cur.tagName.toLowerCase();
                    const id = cur.id || '';
                    const idUnique = Boolean(id) && isUnique('#' + cssEscape(id), cur);
                    let nthOfType = 1;
                    let sameTagCount = 1;
                    if (cur.parentElement) {{
                        const siblings = Array.from(cur.parentElement.children)
                            .filter((c) => c.tagName === cur.tagName);
                        sameTagCount = siblings.length;
                        nthOfType = siblings.indexOf(cur) + 1;
                    }}
                    steps.push({{ tag, id, idUnique, nthOfType, sameTagCount }});
                    if (cur !== el && idUnique) break;
                    cur = cur.parentElement;
                }}
                steps.reverse();
                return steps;
            }};
            const rawText = (document.body && document.body.innerText) ? document.body.innerText : '';
            const limit = {max_chars};
            const truncated = rawText.length > limit;
            const text = truncated ? rawText.slice(0, limit) : rawText;
            const markers = [];
            for (const f of document.querySelectorAll('iframe[src]')) {{
                const s = f.getAttribute('src');
                if (s) markers.push('iframe:' + s);
            }}
            for (const sEl of document.querySelectorAll('script[src]')) {{
                const s = sEl.getAttribute('src');
                if (s) markers.push('script:' + s);
            }}
            for (const el of document.querySelectorAll('[class*="recaptcha"],[class*="hcaptcha"],[class*="turnstile"],[class*="altcha"],altcha-widget,[data-stripe],[autocomplete^="cc-"],input[name*="card"],input[name*="cvv"],input[name*="cvc"]')) {{
                markers.push([el.tagName, el.className || '', el.getAttribute('autocomplete') || '', el.getAttribute('name') || '', el.hasAttribute('data-stripe') ? 'data-stripe' : ''].join(' '));
            }}
            const elements = [];
            for (const el of document.querySelectorAll('a[href],button,input:not([type="password"]),textarea,select')) {{
                if (elements.length >= {MAX_ELEMENTS}) break;
                if (!isVisible(el)) continue;
                const tag = el.tagName.toLowerCase();
                const id = el.id || '';
                const idUnique = Boolean(id) && isUnique('#' + cssEscape(id), el);
                const name = el.getAttribute('name') || '';
                const nameUnique = Boolean(name) && isUnique(tag + '[name="' + escapeAttr(name) + '"]', el);
                const path = buildPath(el);
                const label = (el.innerText || el.getAttribute('aria-label') || el.getAttribute('placeholder') || el.getAttribute('value') || '').trim().slice(0, 80);
                elements.push({{ tag, id, idUnique, name, nameUnique, path, label }});
            }}
            return {{
                url: String(location.href || ''),
                origin: String(location.origin || ''),
                title: String(document.title || ''),
                text,
                truncated,
                markers: markers.slice(0, 128),
                elements
            }};
        }})()"#
    )
}

fn parse_element_item(item: &serde_json::Value) -> Option<BrowserElement> {
    let tag = item.get("tag")?.as_str()?.to_owned();
    let label = item
        .get("label")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned();
    let selector = if let Some(path_arr) = item.get("path").and_then(|v| v.as_array()) {
        let path: Vec<DomPathStep> = path_arr
            .iter()
            .filter_map(|step| {
                Some(DomPathStep {
                    tag: step.get("tag")?.as_str()?.to_owned(),
                    id: step
                        .get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_owned(),
                    id_unique: step
                        .get("idUnique")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                    nth_of_type: step.get("nthOfType").and_then(|v| v.as_u64()).unwrap_or(1)
                        as usize,
                    same_tag_count: step
                        .get("sameTagCount")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(1) as usize,
                })
            })
            .collect();
        let info = DomElementInfo {
            tag: tag.clone(),
            id: item
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_owned(),
            id_unique: item
                .get("idUnique")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            name: item
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_owned(),
            name_unique: item
                .get("nameUnique")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            path,
        };
        build_element_selector(&info)
    } else {
        item.get("selector")?.as_str()?.to_owned()
    };
    Some(BrowserElement {
        tag,
        selector,
        label,
    })
}

async fn inspect_page(
    transport: &dyn CdpTransport,
    max_chars: usize,
) -> Result<PageInspection, BrowserError> {
    let expr = inspect_page_script(max_chars);
    let value = eval_json(transport, &expr).await?;
    let markers = value
        .get("markers")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let elements = value
        .get("elements")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(parse_element_item).collect())
        .unwrap_or_default();
    Ok(PageInspection {
        url: value
            .get("url")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned(),
        origin: value
            .get("origin")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned(),
        title: value
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned(),
        text: value
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned(),
        truncated: value
            .get("truncated")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        markers,
        elements,
    })
}

fn truncate_chars(text: &str, max_chars: usize) -> (String, bool) {
    match text.char_indices().nth(max_chars) {
        Some((end, _)) => (text[..end].to_owned(), true),
        None => (text.to_owned(), false),
    }
}
