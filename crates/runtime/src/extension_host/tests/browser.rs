//! Deterministic unit & mock-CDP tests for isolated-profile interactive browser
//! browsing (`INT-082`, `INT-026`). No real Chrome binary or network is required.
use super::*;
use crate::extension_host::browser::{
    BrowserError, BrowserFuture, BrowserLauncher, BrowserManager, BrowserPolicy,
    BrowserSecretBroker, CdpTransport, PageSignals, detect_stop_reason, validate_navigation_url,
};
use crate::network::{Net, Pending};
use a206_extensions::abi::{
    BrowserConsoleEntry, BrowserReply, BrowserRequest, BrowserStopReason, HostErrorCode, HostReply,
    HostRequest,
};
use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use url::Url;
use zeroize::Zeroizing;

/// Deterministic DNS resolver for tests; never touches the network.
struct MockNet {
    dns: BTreeMap<String, Vec<SocketAddr>>,
}

impl MockNet {
    fn public(hosts: &[&str]) -> Self {
        let mut dns = BTreeMap::new();
        for host in hosts {
            dns.insert(
                (*host).to_owned(),
                vec![SocketAddr::new(
                    IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)),
                    443,
                )],
            );
        }
        Self { dns }
    }

    fn with_ip(mut self, host: &str, ip: IpAddr) -> Self {
        self.dns
            .insert(host.to_owned(), vec![SocketAddr::new(ip, 443)]);
        self
    }
}

impl Net for MockNet {
    fn resolve<'a>(&'a self, host: &'a str) -> Pending<'a, std::io::Result<Vec<SocketAddr>>> {
        let answer = self.dns.get(host).cloned();
        Box::pin(async move {
            answer.ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::NotFound, "mock DNS not found")
            })
        })
    }

    fn get<'a>(
        &'a self,
        _url: &'a Url,
        _host: &'a str,
        _answers: &'a [SocketAddr],
    ) -> Pending<'a, Result<reqwest::Response, reqwest::Error>> {
        Box::pin(async { unreachable!("browser tests never call Net::get") })
    }
}

#[derive(Debug, Clone)]
struct MockPage {
    url: String,
    origin: String,
    title: String,
    text: String,
    markers: Vec<String>,
    element_exists: bool,
}

impl Default for MockPage {
    fn default() -> Self {
        Self {
            url: "https://example.org/".into(),
            origin: "https://example.org".into(),
            title: "Example".into(),
            text: "Welcome to Example".into(),
            markers: vec![],
            element_exists: true,
        }
    }
}

struct MockCdpTransport {
    page: Mutex<MockPage>,
    console: Mutex<Vec<BrowserConsoleEntry>>,
    commands: Mutex<Vec<(String, serde_json::Value)>>,
    closed: AtomicBool,
}

impl MockCdpTransport {
    fn new(page: MockPage) -> Self {
        Self {
            page: Mutex::new(page),
            console: Mutex::new(vec![]),
            commands: Mutex::new(vec![]),
            closed: AtomicBool::new(false),
        }
    }

    fn recorded_commands(&self) -> Vec<(String, serde_json::Value)> {
        self.commands.lock().unwrap().clone()
    }
}

impl CdpTransport for MockCdpTransport {
    fn send<'a>(
        &'a self,
        method: &'a str,
        params: serde_json::Value,
    ) -> BrowserFuture<'a, Result<serde_json::Value, BrowserError>> {
        let method_owned = method.to_owned();
        Box::pin(async move {
            self.commands
                .lock()
                .unwrap()
                .push((method_owned.clone(), params.clone()));
            match method_owned.as_str() {
                "Page.navigate" => {
                    if let Some(nav_url) = params.get("url").and_then(|v| v.as_str()) {
                        let mut page = self.page.lock().unwrap();
                        if page.url == "about:blank" || page.url.is_empty() {
                            page.url = nav_url.to_owned();
                            if let Ok(parsed) = Url::parse(nav_url) {
                                page.origin = parsed.origin().ascii_serialization();
                            }
                        }
                    }
                    Ok(serde_json::json!({ "frameId": "main" }))
                }
                "Runtime.evaluate" => {
                    let expr = params
                        .get("expression")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    let page = self.page.lock().unwrap().clone();
                    if expr.contains("document.querySelector(") {
                        Ok(serde_json::json!({
                            "result": {
                                "value": {
                                    "found": page.element_exists,
                                    "url": page.url,
                                    "origin": page.origin,
                                    "title": page.title,
                                }
                            }
                        }))
                    } else if expr.contains("markers") {
                        Ok(serde_json::json!({
                            "result": {
                                "value": {
                                    "url": page.url,
                                    "origin": page.origin,
                                    "title": page.title,
                                    "text": page.text,
                                    "truncated": false,
                                    "markers": page.markers,
                                    "elements": [
                                        { "tag": "button", "selector": "#go", "label": "Go" }
                                    ]
                                }
                            }
                        }))
                    } else {
                        Ok(serde_json::json!({
                            "result": {
                                "value": {
                                    "url": page.url,
                                    "origin": page.origin,
                                    "title": page.title,
                                }
                            }
                        }))
                    }
                }
                "Input.insertText" => Ok(serde_json::json!({})),
                "Page.captureScreenshot" => {
                    // Minimal valid base64 PNG header bytes.
                    Ok(serde_json::json!({ "data": "iVBORw0KGgo=" }))
                }
                _ => Ok(serde_json::json!({})),
            }
        })
    }

    fn console_entries(&self) -> Vec<BrowserConsoleEntry> {
        self.console.lock().unwrap().clone()
    }

    fn close<'a>(&'a self) -> BrowserFuture<'a, ()> {
        Box::pin(async move {
            self.closed.store(true, Ordering::SeqCst);
        })
    }
}

struct MockLauncher {
    next_page: Mutex<MockPage>,
    launched_profiles: Mutex<Vec<PathBuf>>,
    transports: Mutex<Vec<Arc<MockCdpTransport>>>,
}

impl MockLauncher {
    fn new(page: MockPage) -> Self {
        Self {
            next_page: Mutex::new(page),
            launched_profiles: Mutex::new(vec![]),
            transports: Mutex::new(vec![]),
        }
    }

    fn last_transport(&self) -> Arc<MockCdpTransport> {
        self.transports.lock().unwrap().last().unwrap().clone()
    }
}

impl BrowserLauncher for MockLauncher {
    fn launch<'a>(
        &'a self,
        profile_dir: &'a Path,
    ) -> BrowserFuture<'a, Result<Arc<dyn CdpTransport>, BrowserError>> {
        let dir = profile_dir.to_path_buf();
        Box::pin(async move {
            self.launched_profiles.lock().unwrap().push(dir);
            let page = self.next_page.lock().unwrap().clone();
            let transport = Arc::new(MockCdpTransport::new(page));
            self.transports.lock().unwrap().push(Arc::clone(&transport));
            Ok(transport as Arc<dyn CdpTransport>)
        })
    }
}

/// Mock broker enforcing exact-origin credential binding (`INT-082`).
struct MockSecretBroker {
    allowed_origin: String,
    credential_name: String,
    secret_value: String,
    invocations: Mutex<Vec<(String, String)>>,
}

impl BrowserSecretBroker for MockSecretBroker {
    fn resolve_for_origin<'a>(
        &'a self,
        credential_name: &'a str,
        origin: &'a str,
        _use_for: Option<&'a a206_broker::UseFor>,
    ) -> BrowserFuture<'a, Result<Zeroizing<String>, BrowserError>> {
        let cred = credential_name.to_owned();
        let orig = origin.to_owned();
        Box::pin(async move {
            self.invocations
                .lock()
                .unwrap()
                .push((cred.clone(), orig.clone()));
            if cred == self.credential_name && orig == self.allowed_origin {
                Ok(Zeroizing::new(self.secret_value.clone()))
            } else {
                Err(BrowserError::SecretDenied(
                    "credential not approved for this origin".into(),
                ))
            }
        })
    }
}

fn browser_calls(
    store: &Arc<Mutex<Store>>,
    manager: Arc<BrowserManager>,
    net: Arc<dyn Net>,
    effective: &[Capability],
) -> HostCalls {
    let id = "agent206.browser";
    grant(store, id, effective);
    let mut calls = calls_for(id, store, None, effective);
    calls.browser = manager;
    calls.net = net;
    calls
}

/// INT-082: URL scheme and SSRF guard refuses non-http(s) schemes, embedded
/// credentials, loopback, metadata IPs, and private DNS resolutions.
#[tokio::test]
async fn url_scheme_and_ssrf_guard_refuses_disallowed_destinations() {
    let policy = BrowserPolicy::default();
    let net = MockNet::public(&["public.example"])
        .with_ip("internal.example", IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)))
        .with_ip(
            "meta.example",
            IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)),
        );

    for bad_scheme in [
        "file:///etc/passwd",
        "chrome://settings",
        "javascript:alert(1)",
        "data:text/html,<h1>x</h1>",
        "ftp://public.example/file",
    ] {
        let err = validate_navigation_url(bad_scheme, &policy, &net)
            .await
            .unwrap_err();
        assert!(
            matches!(err, BrowserError::DisallowedScheme),
            "{bad_scheme}: {err:?}"
        );
    }

    for private in [
        "http://127.0.0.1/",
        "https://127.0.0.1:8080/admin",
        "http://169.254.169.254/latest/meta-data/",
        "http://[::1]/",
        "https://localhost/secret",
        "https://sub.localhost/secret",
        "https://internal.example/",
        "https://meta.example/",
    ] {
        let err = validate_navigation_url(private, &policy, &net)
            .await
            .unwrap_err();
        assert!(
            matches!(err, BrowserError::PrivateAddress),
            "{private}: {err:?}"
        );
    }

    let cred_err = validate_navigation_url("https://user:pass@public.example/", &policy, &net)
        .await
        .unwrap_err();
    assert!(matches!(cred_err, BrowserError::CredentialsInUrl));

    let ok = validate_navigation_url("https://public.example/docs", &policy, &net)
        .await
        .unwrap();
    assert_eq!(ok.origin, "https://public.example");
}

/// INT-082: Each session gets a dedicated private (mode 0700) isolated profile
/// directory that is deleted automatically on `CloseSession` AND on `Drop`.
#[tokio::test]
async fn isolated_profile_is_created_with_private_permissions_and_cleaned_up_on_close_and_drop() {
    let dir = tempfile::tempdir().unwrap();
    let profile_root = dir.path().join("browser-profiles");
    let launcher = Arc::new(MockLauncher::new(MockPage::default()));
    let net = MockNet::public(&["example.org"]);

    // 1. Cleanup on explicit CloseSession.
    let manager = BrowserManager::with_parts(
        profile_root.clone(),
        BrowserPolicy::default(),
        Arc::clone(&launcher) as Arc<dyn BrowserLauncher>,
        None,
    );
    let HostReply::Browser(BrowserReply::SessionOpened(info)) = manager
        .handle(BrowserRequest::OpenSession, &net, None)
        .await
        .unwrap()
    else {
        panic!("expected SessionOpened");
    };
    assert!(info.isolated_profile);
    let profile_path = manager.session_profile_path(&info.session_id).unwrap();
    assert!(profile_path.is_dir());
    assert!(profile_path.starts_with(&profile_root));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&profile_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700, "isolated profile must be mode 0700");
    }

    let transport = launcher.last_transport();
    let HostReply::Browser(BrowserReply::SessionClosed { session_id }) = manager
        .handle(
            BrowserRequest::CloseSession {
                session_id: info.session_id.clone(),
            },
            &net,
            None,
        )
        .await
        .unwrap()
    else {
        panic!("expected SessionClosed");
    };
    assert_eq!(session_id, info.session_id);
    assert!(transport.closed.load(Ordering::SeqCst));
    assert!(
        !profile_path.exists(),
        "isolated profile directory must be deleted on close"
    );

    // 2. Cleanup automatically on manager drop without explicit CloseSession.
    let HostReply::Browser(BrowserReply::SessionOpened(info2)) = manager
        .handle(BrowserRequest::OpenSession, &net, None)
        .await
        .unwrap()
    else {
        panic!("expected SessionOpened");
    };
    let profile_path2 = manager.session_profile_path(&info2.session_id).unwrap();
    assert!(profile_path2.is_dir());
    drop(manager);
    assert!(
        !profile_path2.exists(),
        "isolated profile directory must be deleted on drop"
    );
}

/// INT-026, INT-082: CAPTCHA / anti-bot gates (reCAPTCHA, hCaptcha, Cloudflare
/// Turnstile, Altcha) and payment/checkout pages halt automated browsing with a
/// structured `BrowserStopReason` and refuse subsequent automated click/type bypasses.
#[tokio::test]
async fn captcha_and_payment_gates_halt_browsing_and_refuse_bypass() {
    // Pure detector coverage for all required CAPTCHA providers + payment gate.
    for (name, signals, expected) in [
        (
            "reCAPTCHA",
            PageSignals {
                url: "https://example.org/login",
                title: "Sign in",
                text: "Sign in to continue",
                markers: &["https://www.google.com/recaptcha/api.js".into()],
            },
            BrowserStopReason::CaptchaRequired,
        ),
        (
            "hCaptcha",
            PageSignals {
                url: "https://example.org/verify",
                title: "Verify",
                text: "",
                markers: &["div h-captcha data-hcaptcha".into()],
            },
            BrowserStopReason::CaptchaRequired,
        ),
        (
            "Cloudflare Turnstile",
            PageSignals {
                url: "https://example.org/protected",
                title: "Just a moment...",
                text: "Checking your browser before accessing",
                markers: &["https://challenges.cloudflare.com/turnstile/v0/api.js".into()],
            },
            BrowserStopReason::CaptchaRequired,
        ),
        (
            "Altcha",
            PageSignals {
                url: "https://example.org/form",
                title: "Form",
                text: "Verify you are human",
                markers: &["ALTCHA-WIDGET".into()],
            },
            BrowserStopReason::CaptchaRequired,
        ),
        (
            "Stripe Checkout",
            PageSignals {
                url: "https://checkout.stripe.com/c/pay/cs_test_123",
                title: "Checkout",
                text: "Pay now",
                markers: &["input cc-number".into()],
            },
            BrowserStopReason::PaymentApprovalRequired,
        ),
    ] {
        let detected = detect_stop_reason(&signals);
        assert_eq!(
            detected.as_ref().map(|(r, _)| *r),
            Some(expected),
            "{name}: {detected:?}"
        );
    }

    // End-to-end session halt & bypass refusal through BrowserManager.
    let dir = tempfile::tempdir().unwrap();
    let net = MockNet::public(&["protected.example"]);
    let launcher = Arc::new(MockLauncher::new(MockPage {
        url: "https://protected.example/gate".into(),
        origin: "https://protected.example".into(),
        title: "Just a moment...".into(),
        text: "Verify you are human".into(),
        markers: vec!["https://challenges.cloudflare.com/turnstile/v0/api.js".into()],
        element_exists: true,
    }));
    let manager = BrowserManager::with_parts(
        dir.path().join("profiles"),
        BrowserPolicy::default(),
        Arc::clone(&launcher) as Arc<dyn BrowserLauncher>,
        None,
    );

    let HostReply::Browser(BrowserReply::SessionOpened(info)) = manager
        .handle(BrowserRequest::OpenSession, &net, None)
        .await
        .unwrap()
    else {
        panic!("expected SessionOpened");
    };

    let HostReply::Browser(BrowserReply::Navigated(nav)) = manager
        .handle(
            BrowserRequest::Navigate {
                session_id: info.session_id.clone(),
                url: "https://protected.example/gate".into(),
            },
            &net,
            None,
        )
        .await
        .unwrap()
    else {
        panic!("expected Navigated");
    };
    assert_eq!(nav.stop_reason, Some(BrowserStopReason::CaptchaRequired));

    // Attempting to click or type while halted MUST be refused with Denied.
    let click_err = manager
        .handle(
            BrowserRequest::Click {
                session_id: info.session_id.clone(),
                selector: "#continue".into(),
            },
            &net,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(click_err.code, HostErrorCode::Denied);
    assert!(click_err.message.contains("captcha_required"));

    let type_err = manager
        .handle(
            BrowserRequest::Type {
                session_id: info.session_id.clone(),
                selector: "#answer".into(),
                text: "guess".into(),
                clear_first: false,
            },
            &net,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(type_err.code, HostErrorCode::Denied);
}

/// INT-082: `FillSecret` requires BOTH `Capability::Browser` and
/// `Capability::UseSecret`, refuses origin mismatches, fails closed without a
/// broker, and NEVER echoes the secret value in replies or errors.
#[tokio::test]
async fn fill_secret_enforces_capabilities_exact_origin_and_non_echo() {
    let (dir, store) = store();
    let net: Arc<dyn Net> = Arc::new(MockNet::public(&["login.example", "evil.example"]));
    let secret = format!("top-secret-{}", uuid::Uuid::new_v4().simple());

    // 1. Missing UseSecret capability is denied at the gateway policy layer.
    let launcher = Arc::new(MockLauncher::new(MockPage {
        url: "https://login.example/signin".into(),
        origin: "https://login.example".into(),
        title: "Sign In".into(),
        text: "Enter password".into(),
        markers: vec![],
        element_exists: true,
    }));
    let broker = Arc::new(MockSecretBroker {
        allowed_origin: "https://login.example".into(),
        credential_name: "prod_login".into(),
        secret_value: secret.clone(),
        invocations: Mutex::new(vec![]),
    });
    let manager = Arc::new(BrowserManager::with_parts(
        dir.path().join("profiles"),
        BrowserPolicy::default(),
        Arc::clone(&launcher) as Arc<dyn BrowserLauncher>,
        Some(Arc::clone(&broker) as Arc<dyn BrowserSecretBroker>),
    ));

    let mut browser_only = browser_calls(
        &store,
        Arc::clone(&manager),
        Arc::clone(&net),
        &[Capability::Browser],
    );
    let HostReply::Browser(BrowserReply::SessionOpened(info)) = browser_only
        .handle(HostRequest::Browser(BrowserRequest::OpenSession))
        .await
    else {
        panic!("expected SessionOpened");
    };

    let denied_cap = browser_only
        .handle(HostRequest::Browser(BrowserRequest::FillSecret {
            session_id: info.session_id.clone(),
            origin: "https://login.example".into(),
            selector: "#password".into(),
            credential_name: "prod_login".into(),
        }))
        .await;
    assert_eq!(code(denied_cap), Some(HostErrorCode::Denied));
    assert!(
        broker.invocations.lock().unwrap().is_empty(),
        "broker must never be called when UseSecret is not granted"
    );

    // 2. With Browser + UseSecret granted, an origin mismatch MUST fail closed before broker resolution.
    let mut with_secret = browser_calls(
        &store,
        Arc::clone(&manager),
        Arc::clone(&net),
        &[Capability::Browser, Capability::UseSecret],
    );
    let mismatch = with_secret
        .handle(HostRequest::Browser(BrowserRequest::FillSecret {
            session_id: info.session_id.clone(),
            origin: "https://evil.example".into(),
            selector: "#password".into(),
            credential_name: "prod_login".into(),
        }))
        .await;
    let HostReply::Failed(mismatch_err) = mismatch else {
        panic!("expected origin mismatch failure");
    };
    assert_eq!(mismatch_err.code, HostErrorCode::Denied);
    assert!(mismatch_err.message.contains("does not match"));
    assert!(!mismatch_err.message.contains(&secret));
    assert!(
        broker.invocations.lock().unwrap().is_empty(),
        "broker must never be called on live origin mismatch"
    );

    // 3. Exact origin match succeeds, injects via CDP Input.insertText, and NEVER echoes secret in reply.
    let ok_reply = with_secret
        .handle(HostRequest::Browser(BrowserRequest::FillSecret {
            session_id: info.session_id.clone(),
            origin: "https://login.example".into(),
            selector: "#password".into(),
            credential_name: "prod_login".into(),
        }))
        .await;
    let HostReply::Browser(BrowserReply::Acted(acted)) = ok_reply else {
        panic!("expected Acted reply, got {ok_reply:?}");
    };
    let reply_debug = format!("{acted:?}");
    assert!(
        !reply_debug.contains(&secret),
        "secret value must never appear in BrowserActionResult"
    );
    assert!(acted.detail.contains("prod_login"));
    assert!(acted.detail.contains("https://login.example"));
    // Verify CDP Input.insertText received the secret directly (not JS eval).
    let commands = launcher.last_transport().recorded_commands();
    assert!(
        commands
            .iter()
            .any(|(m, p)| m == "Input.insertText" && p["text"] == secret),
        "secret must be injected directly via CDP Input.insertText"
    );
    assert!(
        !commands.iter().any(|(m, p)| {
            m == "Runtime.evaluate"
                && p.get("expression")
                    .and_then(|v| v.as_str())
                    .is_some_and(|e| e.contains(&secret))
        }),
        "secret must never be interpolated into JS Runtime.evaluate"
    );

    // 4. Without a configured broker, FillSecret fails closed.
    let no_broker_mgr = Arc::new(BrowserManager::with_parts(
        dir.path().join("profiles-nobroker"),
        BrowserPolicy::default(),
        Arc::clone(&launcher) as Arc<dyn BrowserLauncher>,
        None,
    ));
    let mut no_broker_calls = browser_calls(
        &store,
        no_broker_mgr,
        Arc::clone(&net),
        &[Capability::Browser, Capability::UseSecret],
    );
    let HostReply::Browser(BrowserReply::SessionOpened(info2)) = no_broker_calls
        .handle(HostRequest::Browser(BrowserRequest::OpenSession))
        .await
    else {
        panic!("expected SessionOpened");
    };
    let closed_err = no_broker_calls
        .handle(HostRequest::Browser(BrowserRequest::FillSecret {
            session_id: info2.session_id,
            origin: "https://login.example".into(),
            selector: "#password".into(),
            credential_name: "prod_login".into(),
        }))
        .await;
    assert_eq!(code(closed_err), Some(HostErrorCode::Denied));
}

/// INT-026: HostCalls enforces `Capability::Browser` on every browser request.
#[tokio::test]
async fn browser_host_calls_require_browser_capability() {
    let (dir, store) = store();
    let net: Arc<dyn Net> = Arc::new(MockNet::public(&["example.org"]));
    let launcher = Arc::new(MockLauncher::new(MockPage::default()));
    let manager = Arc::new(BrowserManager::with_parts(
        dir.path().join("profiles"),
        BrowserPolicy::default(),
        launcher,
        None,
    ));
    let mut ungranted = browser_calls(&store, manager, net, &[]);
    assert_eq!(
        code(
            ungranted
                .handle(HostRequest::Browser(BrowserRequest::OpenSession))
                .await
        ),
        Some(HostErrorCode::Denied)
    );
}
