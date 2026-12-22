//! Isolated-profile interactive browser host driver (`INT-082`, `INT-026`).
//!
//! Each session owns an ephemeral, mode-0700 profile directory (`--user-data-dir`),
//! never touching the user's real browser profile. Navigation validates URL
//! schemes (`http:`/`https:` only) and reuses [`crate::network::public_address`]
//! to refuse private, loopback, and link-local destinations. Pages are inspected
//! for CAPTCHA / anti-bot gates and payment/checkout flows so automated actions
//! halt cleanly instead of attempting bypasses. Brokered vault secret injection
//! (`FillSecret`) verifies the live page's exact origin via CDP and injects the
//! secret directly without exposing it to guest memory, replies, DOM echoes, or
//! logs.
use super::failure;
use crate::network::{Net, public_address};
use a206_core::Ignore;
use a206_extensions::abi::{
    BrowserActionResult, BrowserConsoleEntry, BrowserConsoleLogs, BrowserElement,
    BrowserNavigation, BrowserReply, BrowserRequest, BrowserScreenshot, BrowserSessionInfo,
    BrowserSnapshot, BrowserStopReason, HostErrorCode, HostFailure, HostReply,
};
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use std::{
    collections::{BTreeMap, VecDeque},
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
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message as WsMessage;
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
/// Timeout for a single CDP command roundtrip.
pub const CDP_TIMEOUT: Duration = Duration::from_secs(8);
/// Timeout for launching Chromium and discovering its DevTools WebSocket.
pub const LAUNCH_TIMEOUT: Duration = Duration::from_secs(10);
/// Timeout for DNS resolution during navigation SSRF checks.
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
    #[error("could not start isolated Chromium process")]
    LaunchIo(#[source] std::io::Error),
    #[error("isolated Chromium process did not report a loopback DevTools endpoint in time")]
    LaunchTimeout,
    #[error("Chromium reported an invalid or non-loopback DevTools endpoint")]
    InvalidDevToolsEndpoint,
    #[error("CDP transport failed: {0}")]
    Transport(String),
    #[error("CDP command `{method}` failed: {message}")]
    CdpProtocol { method: String, message: String },
    #[error("CDP command `{0}` timed out")]
    Timeout(String),
    #[error("invalid selector or input: {0}")]
    InvalidInput(String),
    #[error("element matching selector was not found or is not interactable")]
    ElementNotFound,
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
            Self::TooManySessions => HostErrorCode::Budget,
            Self::BrowserNotFound => HostErrorCode::Unsupported,
            Self::ProfileIo(_) | Self::LaunchIo(_) | Self::Poisoned => HostErrorCode::Io,
            Self::Resolve(_)
            | Self::Transport(_)
            | Self::CdpProtocol { .. }
            | Self::InvalidDevToolsEndpoint => HostErrorCode::Network,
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
    if !url.username().is_empty() || url.password().is_some() {
        return Err(BrowserError::CredentialsInUrl);
    }
    let host_str = url.host_str().ok_or(BrowserError::MissingHost)?;
    let origin = url.origin().ascii_serialization();
    if origin == "null" || origin.is_empty() {
        return Err(BrowserError::OpaqueOrigin);
    }
    if !policy.allows_private(host_str) {
        let lower = host_str.to_ascii_lowercase();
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
    Ok(ValidatedUrl { url, origin })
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
    const HOSTED_CHECKOUT_URLS: &[(&str, &str)] = &[
        ("checkout.stripe.com", "Stripe hosted checkout detected"),
        ("paypal.com/checkout", "PayPal checkout detected"),
        ("pay.google.com", "Google Pay checkout detected"),
        ("checkout.shopify.com", "Shopify checkout detected"),
    ];
    for (needle, reason) in HOSTED_CHECKOUT_URLS {
        if url.contains(needle) {
            return Some((BrowserStopReason::PaymentApprovalRequired, (*reason).into()));
        }
    }

    const PAYMENT_MARKERS: &[&str] = &[
        "cc-number",
        "cc-csc",
        "cc-exp",
        "data-stripe",
        "js.stripe.com",
        "card-number",
        "cardnumber",
        "cvv",
        "cvc",
    ];
    let has_payment_marker = PAYMENT_MARKERS.iter().any(|m| has_marker(m));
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

    if has_payment_marker || (checkout_url && checkout_phrase) {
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

    /// Snapshot the session's bounded console log buffer.
    fn console_entries(&self) -> Vec<BrowserConsoleEntry>;

    /// Shut down the CDP connection and terminate the underlying browser process.
    fn close<'a>(&'a self) -> BrowserFuture<'a, ()>;
}

/// Launches an isolated browser bound to a private `profile_dir`.
pub trait BrowserLauncher: Send + Sync {
    fn launch<'a>(
        &'a self,
        profile_dir: &'a Path,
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

/// Real Chromium launcher using an isolated `--user-data-dir` and loopback CDP.
#[derive(Debug, Default)]
pub struct ChromiumLauncher;

impl BrowserLauncher for ChromiumLauncher {
    fn launch<'a>(
        &'a self,
        profile_dir: &'a Path,
    ) -> BrowserFuture<'a, Result<Arc<dyn CdpTransport>, BrowserError>> {
        let profile_dir = profile_dir.to_path_buf();
        Box::pin(async move {
            let binary = discover_chromium_binary().ok_or(BrowserError::BrowserNotFound)?;
            let mut child = tokio::process::Command::new(&binary)
                .arg("--headless=new")
                .arg(format!("--user-data-dir={}", profile_dir.display()))
                .arg("--no-first-run")
                .arg("--no-default-browser-check")
                .arg("--disable-extensions")
                .arg("--disable-background-networking")
                .arg("--disable-sync")
                .arg("--disable-default-apps")
                .arg("--metrics-recording-only")
                .arg("--mute-audio")
                .arg("--remote-debugging-address=127.0.0.1")
                .arg("--remote-debugging-port=0")
                .arg("about:blank")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .map_err(BrowserError::LaunchIo)?;

            let stderr = child.stderr.take().ok_or(BrowserError::LaunchTimeout)?;
            let browser_ws = tokio::time::timeout(LAUNCH_TIMEOUT, read_devtools_ws_url(stderr))
                .await
                .map_err(|_| BrowserError::LaunchTimeout)??;
            let page_ws = resolve_page_target_ws(&browser_ws).await?;
            let transport = WsCdpTransport::connect(&page_ws, child).await?;
            transport.send("Page.enable", serde_json::json!({})).await?;
            transport
                .send("Runtime.enable", serde_json::json!({}))
                .await?;
            transport.send("Log.enable", serde_json::json!({})).await?;
            Ok(Arc::new(transport) as Arc<dyn CdpTransport>)
        })
    }
}

async fn read_devtools_ws_url(stderr: tokio::process::ChildStderr) -> Result<Url, BrowserError> {
    let mut lines = BufReader::new(stderr).lines();
    while let Some(line) = lines.next_line().await.map_err(BrowserError::LaunchIo)? {
        if let Some((_, rest)) = line.split_once("DevTools listening on ") {
            let candidate = rest.trim();
            let parsed =
                Url::parse(candidate).map_err(|_| BrowserError::InvalidDevToolsEndpoint)?;
            ensure_loopback_ws(&parsed)?;
            return Ok(parsed);
        }
    }
    Err(BrowserError::LaunchTimeout)
}

fn ensure_loopback_ws(url: &Url) -> Result<(), BrowserError> {
    if url.scheme() != "ws" {
        return Err(BrowserError::InvalidDevToolsEndpoint);
    }
    let is_loopback = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        None => false,
    };
    if !is_loopback {
        return Err(BrowserError::InvalidDevToolsEndpoint);
    }
    Ok(())
}

async fn resolve_page_target_ws(browser_ws: &Url) -> Result<Url, BrowserError> {
    let port = browser_ws
        .port()
        .ok_or(BrowserError::InvalidDevToolsEndpoint)?;
    let list_url = format!("http://127.0.0.1:{port}/json/list");
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(CDP_TIMEOUT)
        .build()
        .map_err(|e| BrowserError::Transport(e.to_string()))?;
    let targets: Vec<serde_json::Value> = client
        .get(&list_url)
        .send()
        .await
        .map_err(|e| BrowserError::Transport(e.to_string()))?
        .json()
        .await
        .map_err(|e| BrowserError::Transport(e.to_string()))?;
    let page_ws_str = targets
        .iter()
        .find(|t| t.get("type").and_then(|v| v.as_str()) == Some("page"))
        .and_then(|t| t.get("webSocketDebuggerUrl"))
        .and_then(|v| v.as_str())
        .ok_or(BrowserError::InvalidDevToolsEndpoint)?;
    let page_ws = Url::parse(page_ws_str).map_err(|_| BrowserError::InvalidDevToolsEndpoint)?;
    ensure_loopback_ws(&page_ws)?;
    Ok(page_ws)
}

struct OutboundCdp {
    id: u64,
    payload: String,
    reply: oneshot::Sender<Result<serde_json::Value, BrowserError>>,
}

/// WebSocket-backed CDP transport using `tokio-tungstenite` over loopback.
struct WsCdpTransport {
    next_id: AtomicU64,
    tx: mpsc::UnboundedSender<OutboundCdp>,
    console: Arc<Mutex<VecDeque<BrowserConsoleEntry>>>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    child: Mutex<Option<tokio::process::Child>>,
}

impl WsCdpTransport {
    async fn connect(ws_url: &Url, child: tokio::process::Child) -> Result<Self, BrowserError> {
        let (ws_stream, _) = tokio_tungstenite::connect_async(ws_url.as_str())
            .await
            .map_err(|e| BrowserError::Transport(e.to_string()))?;
        let (mut sink, mut stream) = ws_stream.split();
        let (tx, mut rx) = mpsc::unbounded_channel::<OutboundCdp>();
        let console: Arc<Mutex<VecDeque<BrowserConsoleEntry>>> = Arc::default();
        let console_bg = Arc::clone(&console);

        // Single connection task owns the WebSocket and pending request map;
        // aborted and awaited on `close()` or aborted on `Drop`.
        let task = tokio::spawn(async move {
            let mut pending: BTreeMap<
                u64,
                oneshot::Sender<Result<serde_json::Value, BrowserError>>,
            > = BTreeMap::new();
            loop {
                tokio::select! {
                    cmd = rx.recv() => {
                        let Some(cmd) = cmd else {
                            sink.close().await.ignore();
                            break;
                        };
                        pending.insert(cmd.id, cmd.reply);
                        if let Err(err) = sink.send(WsMessage::Text(cmd.payload.into())).await {
                            if let Some(waiter) = pending.remove(&cmd.id) {
                                waiter.send(Err(BrowserError::Transport(err.to_string()))).ignore();
                            }
                            break;
                        }
                    }
                    incoming = stream.next() => {
                        let Some(frame) = incoming else {
                            break;
                        };
                        match frame {
                            Ok(WsMessage::Text(text)) => {
                                handle_cdp_frame(&text, &mut pending, &console_bg);
                            }
                            Ok(WsMessage::Close(_)) => break,
                            Ok(_) => {}
                            Err(err) => {
                                for (_, waiter) in std::mem::take(&mut pending) {
                                    waiter.send(Err(BrowserError::Transport(err.to_string()))).ignore();
                                }
                                break;
                            }
                        }
                    }
                }
            }
            for (_, waiter) in pending {
                waiter
                    .send(Err(BrowserError::Transport("CDP connection closed".into())))
                    .ignore();
            }
        });

        Ok(Self {
            next_id: AtomicU64::new(1),
            tx,
            console,
            task: Mutex::new(Some(task)),
            child: Mutex::new(Some(child)),
        })
    }
}

fn handle_cdp_frame(
    text: &str,
    pending: &mut BTreeMap<u64, oneshot::Sender<Result<serde_json::Value, BrowserError>>>,
    console: &Mutex<VecDeque<BrowserConsoleEntry>>,
) {
    let Ok(msg) = serde_json::from_str::<serde_json::Value>(text) else {
        return;
    };
    if let Some(id) = msg.get("id").and_then(|v| v.as_u64()) {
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

impl CdpTransport for WsCdpTransport {
    fn send<'a>(
        &'a self,
        method: &'a str,
        params: serde_json::Value,
    ) -> BrowserFuture<'a, Result<serde_json::Value, BrowserError>> {
        let method_owned = method.to_owned();
        Box::pin(async move {
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let payload = serde_json::json!({
                "id": id,
                "method": method_owned,
                "params": params,
            })
            .to_string();
            let (reply_tx, reply_rx) = oneshot::channel();
            self.tx
                .send(OutboundCdp {
                    id,
                    payload,
                    reply: reply_tx,
                })
                .map_err(|_| BrowserError::Transport("CDP channel closed".into()))?;
            tokio::time::timeout(CDP_TIMEOUT, reply_rx)
                .await
                .map_err(|_| BrowserError::Timeout(method_owned.clone()))?
                .map_err(|_| BrowserError::Transport("CDP responder dropped".into()))?
        })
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

impl Drop for WsCdpTransport {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.task.lock()
            && let Some(handle) = guard.take()
        {
            // Explicitly abort the background WebSocket loop when dropped synchronously.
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
        net: &dyn Net,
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
        net: &dyn Net,
        use_for: Option<&a206_broker::UseFor>,
    ) -> Result<BrowserReply, BrowserError> {
        match request {
            BrowserRequest::OpenSession => self.open_session().await,
            BrowserRequest::Navigate { session_id, url } => {
                self.navigate(&session_id, &url, net).await
            }
            BrowserRequest::Snapshot {
                session_id,
                max_chars,
            } => self.snapshot(&session_id, max_chars, net).await,
            BrowserRequest::Click {
                session_id,
                selector,
            } => self.click(&session_id, &selector).await,
            BrowserRequest::Type {
                session_id,
                selector,
                text,
                clear_first,
            } => {
                self.type_text(&session_id, &selector, &text, clear_first)
                    .await
            }
            BrowserRequest::FillSecret {
                session_id,
                origin,
                selector,
                credential_name,
            } => {
                self.fill_secret(&session_id, &origin, &selector, &credential_name, use_for)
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

    async fn open_session(&self) -> Result<BrowserReply, BrowserError> {
        {
            let guard = self.sessions.lock().map_err(|_| BrowserError::Poisoned)?;
            if guard.len() >= MAX_SESSIONS {
                return Err(BrowserError::TooManySessions);
            }
        }
        let profile = IsolatedProfile::create(&self.profile_root)?;
        let transport = self.launcher.launch(profile.path()).await?;
        let session_id = format!("br-{}", uuid::Uuid::new_v4().simple());
        let session = Arc::new(BrowserSession {
            id: session_id.clone(),
            _profile: profile,
            transport,
            gate: Mutex::new(SessionGateState::default()),
        });
        // Never hold the std lock across an await: decide first, close after.
        let full = {
            let mut guard = self.sessions.lock().map_err(|_| BrowserError::Poisoned)?;
            if guard.len() >= MAX_SESSIONS {
                true
            } else {
                guard.insert(session_id.clone(), Arc::clone(&session));
                false
            }
        };
        if full {
            session.transport.close().await;
            return Err(BrowserError::TooManySessions);
        }
        Ok(BrowserReply::SessionOpened(BrowserSessionInfo {
            session_id,
            isolated_profile: true,
        }))
    }

    async fn navigate(
        &self,
        session_id: &str,
        raw_url: &str,
        net: &dyn Net,
    ) -> Result<BrowserReply, BrowserError> {
        let validated = validate_navigation_url(raw_url, &self.policy, net).await?;
        let session = self.get_session(session_id)?;
        session
            .transport
            .send(
                "Page.navigate",
                serde_json::json!({ "url": validated.url.as_str() }),
            )
            .await?;

        let inspected = inspect_page(session.transport.as_ref(), DEFAULT_SNAPSHOT_CHARS).await?;
        // Re-validate final landed URL to catch HTTP/JS redirects to disallowed schemes or private IPs.
        let final_validated = if inspected.url.is_empty() || inspected.url == "about:blank" {
            validated
        } else {
            validate_navigation_url(&inspected.url, &self.policy, net).await?
        };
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
        Ok(BrowserReply::Navigated(BrowserNavigation {
            session_id: session.id.clone(),
            url: final_validated.url.into(),
            origin: final_validated.origin,
            title: inspected.title,
            stop_reason,
            stop_detail,
        }))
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

    async fn click(&self, session_id: &str, selector: &str) -> Result<BrowserReply, BrowserError> {
        validate_selector(selector)?;
        let session = self.get_session(session_id)?;
        ensure_not_halted(&session)?;
        let sel_json = serde_json::to_string(selector)
            .map_err(|e| BrowserError::InvalidInput(e.to_string()))?;
        let expr = format!(
            "(() => {{ const el = document.querySelector({sel_json}); if (!el) return {{ found: false }}; el.scrollIntoView({{ block: 'center' }}); el.click(); return {{ found: true, url: location.href, origin: location.origin, title: document.title || '' }}; }})()"
        );
        let value = eval_json(session.transport.as_ref(), &expr).await?;
        if !value
            .get("found")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            return Err(BrowserError::ElementNotFound);
        }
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
    ) -> Result<BrowserReply, BrowserError> {
        validate_selector(selector)?;
        if text.len() > MAX_TYPE_LEN {
            return Err(BrowserError::InvalidInput(format!(
                "text exceeds {MAX_TYPE_LEN} bytes"
            )));
        }
        let session = self.get_session(session_id)?;
        ensure_not_halted(&session)?;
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
        ensure_not_halted(&session)?;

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

        // Focus & clear target input without ever reading back its value.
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
    let sel_json =
        serde_json::to_string(selector).map_err(|e| BrowserError::InvalidInput(e.to_string()))?;
    let clear_js = if clear_first {
        "if ('value' in el) el.value = '';"
    } else {
        ""
    };
    let expr = format!(
        "(() => {{ const el = document.querySelector({sel_json}); if (!el) return {{ found: false }}; el.scrollIntoView({{ block: 'center' }}); el.focus(); {clear_js} return {{ found: true }}; }})()"
    );
    let value = eval_json(transport, &expr).await?;
    if !value
        .get("found")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return Err(BrowserError::ElementNotFound);
    }
    Ok(())
}

async fn inspect_page(
    transport: &dyn CdpTransport,
    max_chars: usize,
) -> Result<PageInspection, BrowserError> {
    let expr = format!(
        r#"(() => {{
            const rawText = (document.body && document.body.innerText) ? document.body.innerText : '';
            const limit = {max_chars};
            const truncated = rawText.length > limit;
            const text = truncated ? rawText.slice(0, limit) : rawText;
            const markers = [];
            for (const f of document.querySelectorAll('iframe[src], script[src]')) {{
                const s = f.getAttribute('src');
                if (s) markers.push(s);
            }}
            for (const el of document.querySelectorAll('[class*="recaptcha"],[class*="hcaptcha"],[class*="turnstile"],[class*="altcha"],altcha-widget,[data-stripe],[autocomplete^="cc-"],input[name*="card"],input[name*="cvv"],input[name*="cvc"]')) {{
                markers.push([el.tagName, el.className || '', el.getAttribute('autocomplete') || '', el.getAttribute('name') || '', el.hasAttribute('data-stripe') ? 'data-stripe' : ''].join(' '));
            }}
            const elements = [];
            for (const el of document.querySelectorAll('a[href],button,input:not([type="password"]),textarea,select')) {{
                if (elements.length >= {MAX_ELEMENTS}) break;
                const tag = el.tagName.toLowerCase();
                const id = el.id ? '#' + el.id : '';
                const name = el.getAttribute('name') ? '[name="' + el.getAttribute('name') + '"]' : '';
                const selector = id || (tag + name);
                const label = (el.innerText || el.getAttribute('aria-label') || el.getAttribute('placeholder') || el.getAttribute('value') || '').trim().slice(0, 80);
                elements.push({{ tag, selector, label }});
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
    );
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
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    Some(BrowserElement {
                        tag: item.get("tag")?.as_str()?.to_owned(),
                        selector: item.get("selector")?.as_str()?.to_owned(),
                        label: item
                            .get("label")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_owned(),
                    })
                })
                .collect()
        })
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
