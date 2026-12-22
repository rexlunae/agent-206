//! Deterministic unit & mock-CDP tests for isolated-profile interactive browser
//! browsing (`INT-082`, `INT-026`). No real Chrome binary or network is required.
use super::*;
use crate::extension_host::browser::{
    BrowserError, BrowserFuture, BrowserLauncher, BrowserManager, BrowserPolicy,
    BrowserSecretBroker, CdpTransport, DomElementInfo, DomPathStep, MAX_SESSIONS, PageSignals,
    PipeCdpTransport, build_element_selector, chromium_launch_args, click_element_script,
    detect_stop_reason, escape_css_ident, escape_css_string, focus_input_script,
    validate_intercepted_request_url, validate_navigation_url,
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
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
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
enum MockClickOutcome {
    Ok,
    NotFound,
    NotVisible,
    Disabled,
}

#[derive(Debug, Clone)]
enum MockFocusOutcome {
    Ok,
    NotFound,
    NotVisible,
    Disabled,
    ReadOnly,
    NotEditable,
    NotFocused,
}

#[derive(Debug, Clone)]
struct MockPage {
    url: String,
    origin: String,
    title: String,
    text: String,
    markers: Vec<String>,
    elements_json: serde_json::Value,
    click_outcome: MockClickOutcome,
    focus_outcome: MockFocusOutcome,
    nav_error_text: Option<String>,
    nav_loader_id: Option<String>,
    /// Optional URL to land on ONLY after `wait_for_navigation` completes.
    url_after_load: Option<String>,
    /// Keep `about:blank` even after `Page.navigate` returns without `errorText`.
    stay_blank_on_navigate: bool,
    /// Optional policy error simulated from pre-request Fetch interception.
    blocked_document_private: bool,
}

impl Default for MockPage {
    fn default() -> Self {
        Self {
            url: "https://example.org/".into(),
            origin: "https://example.org".into(),
            title: "Example".into(),
            text: "Welcome to Example".into(),
            markers: vec![],
            elements_json: serde_json::json!([
                { "tag": "button", "selector": "#go", "label": "Go" }
            ]),
            click_outcome: MockClickOutcome::Ok,
            focus_outcome: MockFocusOutcome::Ok,
            nav_error_text: None,
            nav_loader_id: None,
            url_after_load: None,
            stay_blank_on_navigate: false,
            blocked_document_private: false,
        }
    }
}

struct MockCdpTransport {
    page: Mutex<MockPage>,
    console: Mutex<Vec<BrowserConsoleEntry>>,
    commands: Mutex<Vec<(String, serde_json::Value)>>,
    waited_loaders: Mutex<Vec<(String, String)>>,
    blocked_document: Mutex<Option<BrowserError>>,
    closed: AtomicBool,
}

impl MockCdpTransport {
    fn new(page: MockPage) -> Self {
        Self {
            page: Mutex::new(page),
            console: Mutex::new(vec![]),
            commands: Mutex::new(vec![]),
            waited_loaders: Mutex::new(vec![]),
            blocked_document: Mutex::new(None),
            closed: AtomicBool::new(false),
        }
    }

    fn recorded_commands(&self) -> Vec<(String, serde_json::Value)> {
        self.commands.lock().unwrap().clone()
    }

    fn waited_loaders(&self) -> Vec<(String, String)> {
        self.waited_loaders.lock().unwrap().clone()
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
                    let mut page = self.page.lock().unwrap();
                    if page.blocked_document_private {
                        *self.blocked_document.lock().unwrap() = Some(BrowserError::PrivateAddress);
                    }
                    if let Some(error_text) = page.nav_error_text.clone() {
                        return Ok(serde_json::json!({
                            "frameId": "main",
                            "errorText": error_text,
                        }));
                    }
                    if !page.stay_blank_on_navigate
                        && page.url_after_load.is_none()
                        && let Some(nav_url) = params.get("url").and_then(|v| v.as_str())
                        && (page.url == "about:blank" || page.url.is_empty())
                    {
                        page.url = nav_url.to_owned();
                        if let Ok(parsed) = Url::parse(nav_url) {
                            page.origin = parsed.origin().ascii_serialization();
                        }
                    }
                    if let Some(loader_id) = page.nav_loader_id.clone() {
                        Ok(serde_json::json!({
                            "frameId": "main",
                            "loaderId": loader_id,
                        }))
                    } else {
                        Ok(serde_json::json!({ "frameId": "main" }))
                    }
                }
                "Runtime.evaluate" => {
                    let expr = params
                        .get("expression")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    let page = self.page.lock().unwrap().clone();
                    if expr.contains("NON_TEXT_INPUTS") {
                        let val = match page.focus_outcome {
                            MockFocusOutcome::Ok => serde_json::json!({
                                "status": "ok",
                                "found": true,
                                "focused": true,
                            }),
                            MockFocusOutcome::NotFound => serde_json::json!({
                                "status": "not_found",
                                "found": false,
                                "focused": false,
                            }),
                            MockFocusOutcome::NotVisible => serde_json::json!({
                                "status": "not_visible",
                                "found": false,
                                "focused": false,
                                "reason": "matching elements are hidden",
                            }),
                            MockFocusOutcome::Disabled => serde_json::json!({
                                "status": "disabled",
                                "found": false,
                                "focused": false,
                                "reason": "target input is disabled",
                            }),
                            MockFocusOutcome::ReadOnly => serde_json::json!({
                                "status": "readonly",
                                "found": false,
                                "focused": false,
                                "reason": "target input is read-only",
                            }),
                            MockFocusOutcome::NotEditable => serde_json::json!({
                                "status": "not_editable",
                                "found": false,
                                "focused": false,
                                "reason": "target element is not an editable input",
                            }),
                            MockFocusOutcome::NotFocused => serde_json::json!({
                                "status": "not_focused",
                                "found": false,
                                "focused": false,
                                "reason": "target input did not receive focus",
                            }),
                        };
                        Ok(serde_json::json!({ "result": { "value": val } }))
                    } else if expr.contains("el.click()") {
                        let val = match page.click_outcome {
                            MockClickOutcome::Ok => serde_json::json!({
                                "status": "ok",
                                "found": true,
                                "url": page.url,
                                "origin": page.origin,
                                "title": page.title,
                            }),
                            MockClickOutcome::NotFound => serde_json::json!({
                                "status": "not_found",
                                "found": false,
                            }),
                            MockClickOutcome::NotVisible => serde_json::json!({
                                "status": "not_visible",
                                "found": false,
                                "reason": "matching elements are hidden",
                            }),
                            MockClickOutcome::Disabled => serde_json::json!({
                                "status": "disabled",
                                "found": false,
                                "reason": "matching element is disabled",
                            }),
                        };
                        Ok(serde_json::json!({ "result": { "value": val } }))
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
                                    "elements": page.elements_json,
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
                "Page.captureScreenshot" => Ok(serde_json::json!({ "data": "iVBORw0KGgo=" })),
                _ => Ok(serde_json::json!({})),
            }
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
            self.waited_loaders
                .lock()
                .unwrap()
                .push((frame_id, loader_id));
            let mut page = self.page.lock().unwrap();
            if let Some(landed) = page.url_after_load.take() {
                page.url = landed.clone();
                if let Ok(parsed) = Url::parse(&landed) {
                    page.origin = parsed.origin().ascii_serialization();
                }
            }
            Ok(())
        })
    }

    fn clear_blocked_document_error(&self) {
        *self.blocked_document.lock().unwrap() = None;
    }

    fn take_blocked_document_error(&self) -> Option<BrowserError> {
        self.blocked_document.lock().unwrap().take()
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
        _policy: &'a BrowserPolicy,
        _net: Arc<dyn Net>,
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
    let net: Arc<dyn Net> = Arc::new(MockNet::public(&["example.org"]));

    // 1. Cleanup on explicit CloseSession.
    let manager = BrowserManager::with_parts(
        profile_root.clone(),
        BrowserPolicy::default(),
        Arc::clone(&launcher) as Arc<dyn BrowserLauncher>,
        None,
    );
    let HostReply::Browser(BrowserReply::SessionOpened(info)) = manager
        .handle(BrowserRequest::OpenSession, Arc::clone(&net), None)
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
            Arc::clone(&net),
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
        .handle(BrowserRequest::OpenSession, Arc::clone(&net), None)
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

/// Finding 1: Failed initial `OpenAndNavigate` (both refused URLs and CDP
/// navigation failures) never leaks session slots or profile directories, while
/// a failed `Navigate` on an existing session keeps that reused session alive.
#[tokio::test]
async fn open_and_navigate_failure_does_not_leak_session_slots_or_profiles() {
    let dir = tempfile::tempdir().unwrap();
    let profile_root = dir.path().join("profiles");
    let net: Arc<dyn Net> = Arc::new(MockNet::public(&["public.example"]));
    let launcher = Arc::new(MockLauncher::new(MockPage {
        url: "about:blank".into(),
        origin: String::new(),
        nav_error_text: Some("net::ERR_CONNECTION_REFUSED".into()),
        ..MockPage::default()
    }));
    let manager = BrowserManager::with_parts(
        profile_root.clone(),
        BrowserPolicy::default(),
        Arc::clone(&launcher) as Arc<dyn BrowserLauncher>,
        None,
    );

    // More than MAX_SESSIONS refused private URLs consume zero slots and launch nothing.
    for _ in 0..(MAX_SESSIONS + 2) {
        let err = manager
            .handle(
                BrowserRequest::OpenAndNavigate {
                    url: "http://127.0.0.1/admin".into(),
                },
                Arc::clone(&net),
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, HostErrorCode::Denied);
    }
    assert_eq!(manager.session_count(), 0);
    assert!(launcher.launched_profiles.lock().unwrap().is_empty());

    // More than MAX_SESSIONS CDP navigation failures close every process, delete
    // every isolated profile, and consume zero session slots.
    for _ in 0..(MAX_SESSIONS + 2) {
        let err = manager
            .handle(
                BrowserRequest::OpenAndNavigate {
                    url: "https://public.example/down".into(),
                },
                Arc::clone(&net),
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, HostErrorCode::Network);
        assert!(err.message.contains("ERR_CONNECTION_REFUSED"));
    }
    assert_eq!(manager.session_count(), 0);
    for transport in launcher.transports.lock().unwrap().iter() {
        assert!(
            transport.closed.load(Ordering::SeqCst),
            "uncommitted failed session transport must be closed"
        );
    }
    for profile_path in launcher.launched_profiles.lock().unwrap().iter() {
        assert!(
            !profile_path.exists(),
            "uncommitted failed session profile must be deleted"
        );
    }

    // Now a valid public OpenAndNavigate succeeds without hitting TooManySessions.
    *launcher.next_page.lock().unwrap() = MockPage {
        url: "about:blank".into(),
        origin: String::new(),
        title: "Public".into(),
        ..MockPage::default()
    };
    let HostReply::Browser(BrowserReply::Navigated(nav)) = manager
        .handle(
            BrowserRequest::OpenAndNavigate {
                url: "https://public.example/home".into(),
            },
            Arc::clone(&net),
            None,
        )
        .await
        .unwrap()
    else {
        panic!("expected Navigated");
    };
    assert_eq!(manager.session_count(), 1);
    assert_eq!(nav.url, "https://public.example/home");

    // Reusing that session with a refused URL fails WITHOUT closing the session.
    let err = manager
        .handle(
            BrowserRequest::Navigate {
                session_id: nav.session_id.clone(),
                url: "http://127.0.0.1/secret".into(),
            },
            Arc::clone(&net),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, HostErrorCode::Denied);
    assert_eq!(manager.session_count(), 1);
    assert!(!launcher.last_transport().closed.load(Ordering::SeqCst));
}

/// Finding 2: Snapshot selectors uniquely resolve unnamed sibling buttons and
/// repeated-name inputs via position-qualified DOM paths, and properly escape
/// CSS punctuation in IDs and names so they round-trip cleanly.
#[tokio::test]
async fn snapshot_selectors_uniquely_target_unnamed_buttons_and_escape_css_punctuation() {
    // Minimal deterministic DOM tree + CSS selector resolver to prove selectors
    // uniquely identify the intended element (not the first matching tag/name).
    #[derive(Clone)]
    struct Node {
        tag: &'static str,
        id: &'static str,
        name: &'static str,
        label: &'static str,
        children: Vec<Node>,
    }

    fn unescape_css_ident(sel: &str) -> String {
        let mut out = String::new();
        let mut chars = sel.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                let mut hex = String::new();
                while let Some(&next) = chars.peek() {
                    if next.is_ascii_hexdigit() && hex.len() < 6 {
                        hex.push(next);
                        chars.next();
                    } else {
                        break;
                    }
                }
                if !hex.is_empty() {
                    if chars.peek() == Some(&' ') {
                        chars.next();
                    }
                    if let Ok(cp) = u32::from_str_radix(&hex, 16)
                        && let Some(decoded) = char::from_u32(cp)
                    {
                        out.push(decoded);
                    }
                } else if let Some(lit) = chars.next() {
                    out.push(lit);
                }
            } else {
                out.push(ch);
            }
        }
        out
    }

    fn resolve<'a>(root: &'a Node, selector: &str) -> Vec<&'a Node> {
        if let Some(escaped_id) = selector.strip_prefix('#')
            && !escaped_id.contains(" > ")
        {
            let target_id = unescape_css_ident(escaped_id);
            fn walk<'a>(n: &'a Node, target_id: &str, out: &mut Vec<&'a Node>) {
                if n.id == target_id {
                    out.push(n);
                }
                for child in &n.children {
                    walk(child, target_id, out);
                }
            }
            let mut found = Vec::new();
            walk(root, &target_id, &mut found);
            return found;
        }
        if let Some((tag, rest)) = selector.split_once("[name=\"")
            && let Some(raw_name) = rest.strip_suffix("\"]")
            && !selector.contains(" > ")
        {
            let target_name = raw_name.replace("\\\"", "\"").replace("\\\\", "\\");
            fn walk_name<'a>(n: &'a Node, tag: &str, target_name: &str, out: &mut Vec<&'a Node>) {
                if n.tag == tag && n.name == target_name {
                    out.push(n);
                }
                for child in &n.children {
                    walk_name(child, tag, target_name, out);
                }
            }
            let mut found = Vec::new();
            walk_name(root, tag, &target_name, &mut found);
            return found;
        }
        let parts: Vec<&str> = selector.split(" > ").collect();
        let mut current: Vec<&Node> = vec![root];
        for (i, part) in parts.iter().enumerate() {
            if i == 0 {
                if let Some(escaped_id) = part.strip_prefix('#') {
                    let target_id = unescape_css_ident(escaped_id);
                    current = resolve(root, &format!("#{escaped_id}"));
                    current.retain(|n| n.id == target_id);
                } else if *part != root.tag {
                    return vec![];
                }
                continue;
            }
            let (tag, nth) = if let Some((t, rest)) = part.split_once(":nth-of-type(") {
                let idx = rest.trim_end_matches(')').parse::<usize>().unwrap();
                (t, Some(idx))
            } else {
                (*part, None)
            };
            let mut next = Vec::new();
            for parent in current {
                let same_tag: Vec<&Node> =
                    parent.children.iter().filter(|c| c.tag == tag).collect();
                match nth {
                    Some(k) => {
                        if let Some(child) = same_tag.get(k - 1) {
                            next.push(*child);
                        }
                    }
                    None => next.extend(same_tag),
                }
            }
            current = next;
        }
        current
    }

    let dom = Node {
        tag: "html",
        id: "",
        name: "",
        label: "",
        children: vec![Node {
            tag: "body",
            id: "",
            name: "",
            label: "",
            children: vec![Node {
                tag: "form",
                id: "edit:form.main",
                name: "",
                label: "",
                children: vec![
                    Node {
                        tag: "button",
                        id: "",
                        name: "",
                        label: "Cancel",
                        children: vec![],
                    },
                    Node {
                        tag: "button",
                        id: "",
                        name: "",
                        label: "Save",
                        children: vec![],
                    },
                    Node {
                        tag: "input",
                        id: "",
                        name: "item",
                        label: "First item",
                        children: vec![],
                    },
                    Node {
                        tag: "input",
                        id: "",
                        name: "item",
                        label: "Second item",
                        children: vec![],
                    },
                    Node {
                        tag: "button",
                        id: "123:btn.go[0]",
                        name: "",
                        label: "Punctuated",
                        children: vec![],
                    },
                ],
            }],
        }],
    };

    // 1. Two unnamed buttons -> distinct selectors; second resolves ONLY to Save.
    let cancel_sel = build_element_selector(&DomElementInfo {
        tag: "button".into(),
        id: String::new(),
        id_unique: false,
        name: String::new(),
        name_unique: false,
        path: vec![
            DomPathStep {
                tag: "form".into(),
                id: "edit:form.main".into(),
                id_unique: true,
                nth_of_type: 1,
                same_tag_count: 1,
            },
            DomPathStep {
                tag: "button".into(),
                id: String::new(),
                id_unique: false,
                nth_of_type: 1,
                same_tag_count: 3,
            },
        ],
    });
    let save_sel = build_element_selector(&DomElementInfo {
        tag: "button".into(),
        id: String::new(),
        id_unique: false,
        name: String::new(),
        name_unique: false,
        path: vec![
            DomPathStep {
                tag: "form".into(),
                id: "edit:form.main".into(),
                id_unique: true,
                nth_of_type: 1,
                same_tag_count: 1,
            },
            DomPathStep {
                tag: "button".into(),
                id: String::new(),
                id_unique: false,
                nth_of_type: 2,
                same_tag_count: 3,
            },
        ],
    });
    assert_ne!(cancel_sel, save_sel);
    assert_eq!(save_sel, r"#edit\:form\.main > button:nth-of-type(2)");
    let matched = resolve(&dom, &save_sel);
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0].label, "Save");

    // 2. Repeated `name="item"` falls back to position-qualified DOM path.
    let second_item_sel = build_element_selector(&DomElementInfo {
        tag: "input".into(),
        id: String::new(),
        id_unique: false,
        name: "item".into(),
        name_unique: false,
        path: vec![
            DomPathStep {
                tag: "form".into(),
                id: "edit:form.main".into(),
                id_unique: true,
                nth_of_type: 1,
                same_tag_count: 1,
            },
            DomPathStep {
                tag: "input".into(),
                id: String::new(),
                id_unique: false,
                nth_of_type: 2,
                same_tag_count: 2,
            },
        ],
    });
    assert_eq!(second_item_sel, r"#edit\:form\.main > input:nth-of-type(2)");
    let matched_input = resolve(&dom, &second_item_sel);
    assert_eq!(matched_input.len(), 1);
    assert_eq!(matched_input[0].label, "Second item");

    // 3. ID with leading digit and CSS punctuation escapes & round-trips.
    let punct_sel = build_element_selector(&DomElementInfo {
        tag: "button".into(),
        id: "123:btn.go[0]".into(),
        id_unique: true,
        name: String::new(),
        name_unique: false,
        path: vec![],
    });
    assert_eq!(punct_sel, r"#\31 23\:btn\.go\[0\]");
    let matched_punct = resolve(&dom, &punct_sel);
    assert_eq!(matched_punct.len(), 1);
    assert_eq!(matched_punct[0].label, "Punctuated");
    assert_eq!(
        unescape_css_ident(&escape_css_ident("123:btn.go[0]")),
        "123:btn.go[0]"
    );

    // 4. Attribute selector string escaping for quotes & backslashes.
    assert_eq!(escape_css_string("a\"b\\c"), "a\\\"b\\\\c");
    let attr_sel = build_element_selector(&DomElementInfo {
        tag: "input".into(),
        id: String::new(),
        id_unique: false,
        name: "user\"name\\1".into(),
        name_unique: true,
        path: vec![],
    });
    assert_eq!(attr_sel, r#"input[name="user\"name\\1"]"#);

    // 5. End-to-end BrowserRequest::Snapshot converts raw DOM path descriptors.
    let dir = tempfile::tempdir().unwrap();
    let net: Arc<dyn Net> = Arc::new(MockNet::public(&["example.org"]));
    let launcher = Arc::new(MockLauncher::new(MockPage {
        elements_json: serde_json::json!([
            {
                "tag": "button",
                "id": "",
                "idUnique": false,
                "name": "",
                "nameUnique": false,
                "label": "Cancel",
                "path": [
                    { "tag": "form", "id": "edit:form", "idUnique": true, "nthOfType": 1, "sameTagCount": 1 },
                    { "tag": "button", "id": "", "idUnique": false, "nthOfType": 1, "sameTagCount": 2 }
                ]
            },
            {
                "tag": "button",
                "id": "",
                "idUnique": false,
                "name": "",
                "nameUnique": false,
                "label": "Save",
                "path": [
                    { "tag": "form", "id": "edit:form", "idUnique": true, "nthOfType": 1, "sameTagCount": 1 },
                    { "tag": "button", "id": "", "idUnique": false, "nthOfType": 2, "sameTagCount": 2 }
                ]
            }
        ]),
        ..MockPage::default()
    }));
    let manager = BrowserManager::with_parts(
        dir.path().join("profiles"),
        BrowserPolicy::default(),
        Arc::clone(&launcher) as Arc<dyn BrowserLauncher>,
        None,
    );
    let HostReply::Browser(BrowserReply::SessionOpened(info)) = manager
        .handle(BrowserRequest::OpenSession, Arc::clone(&net), None)
        .await
        .unwrap()
    else {
        panic!("expected SessionOpened");
    };
    let HostReply::Browser(BrowserReply::Snapshot(snap)) = manager
        .handle(
            BrowserRequest::Snapshot {
                session_id: info.session_id,
                max_chars: None,
            },
            Arc::clone(&net),
            None,
        )
        .await
        .unwrap()
    else {
        panic!("expected Snapshot");
    };
    assert_eq!(snap.interactive_elements.len(), 2);
    assert_eq!(
        snap.interactive_elements[0].selector,
        r"#edit\:form > button:nth-of-type(1)"
    );
    assert_eq!(
        snap.interactive_elements[1].selector,
        r"#edit\:form > button:nth-of-type(2)"
    );
}

/// Finding 3: CDP `Page.navigate` `errorText` is propagated as failure,
/// cross-document navigations await `loaderId` readiness before inspecting,
/// same-document navigations skip loader waiting, and remaining on `about:blank`
/// is never reported as a successful navigation.
#[tokio::test]
async fn navigate_propagates_cdp_error_text_and_waits_for_loader_readiness() {
    let dir = tempfile::tempdir().unwrap();
    let net: Arc<dyn Net> = Arc::new(MockNet::public(&["public.example"]));

    // 1. CDP normal reply carrying `errorText` must fail.
    let launcher = Arc::new(MockLauncher::new(MockPage {
        url: "about:blank".into(),
        origin: String::new(),
        nav_error_text: Some("net::ERR_NAME_NOT_RESOLVED".into()),
        ..MockPage::default()
    }));
    let manager = BrowserManager::with_parts(
        dir.path().join("profiles-err"),
        BrowserPolicy::default(),
        Arc::clone(&launcher) as Arc<dyn BrowserLauncher>,
        None,
    );
    let HostReply::Browser(BrowserReply::SessionOpened(info)) = manager
        .handle(BrowserRequest::OpenSession, Arc::clone(&net), None)
        .await
        .unwrap()
    else {
        panic!("expected SessionOpened");
    };
    let err = manager
        .handle(
            BrowserRequest::Navigate {
                session_id: info.session_id,
                url: "https://public.example/missing".into(),
            },
            Arc::clone(&net),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, HostErrorCode::Network);
    assert!(err.message.contains("ERR_NAME_NOT_RESOLVED"));

    // 2. Cross-document navigation waits for `loaderId` before inspecting.
    let launcher_loader = Arc::new(MockLauncher::new(MockPage {
        url: "about:blank".into(),
        origin: String::new(),
        nav_loader_id: Some("loader-99".into()),
        url_after_load: Some("https://public.example/loaded".into()),
        ..MockPage::default()
    }));
    let mgr_loader = BrowserManager::with_parts(
        dir.path().join("profiles-loader"),
        BrowserPolicy::default(),
        Arc::clone(&launcher_loader) as Arc<dyn BrowserLauncher>,
        None,
    );
    let HostReply::Browser(BrowserReply::Navigated(nav)) = mgr_loader
        .handle(
            BrowserRequest::OpenAndNavigate {
                url: "https://public.example/loaded".into(),
            },
            Arc::clone(&net),
            None,
        )
        .await
        .unwrap()
    else {
        panic!("expected Navigated");
    };
    assert_eq!(nav.url, "https://public.example/loaded");
    assert_eq!(
        launcher_loader.last_transport().waited_loaders(),
        vec![("main".into(), "loader-99".into())]
    );

    // 3. Same-document navigation (no `loaderId`) does not wait for a loader.
    {
        let transport = launcher_loader.last_transport();
        let mut page = transport.page.lock().unwrap();
        page.nav_loader_id = None;
        page.url = "https://public.example/loaded#section".into();
    }
    let HostReply::Browser(BrowserReply::Navigated(same_doc)) = mgr_loader
        .handle(
            BrowserRequest::Navigate {
                session_id: nav.session_id.clone(),
                url: "https://public.example/loaded#section".into(),
            },
            Arc::clone(&net),
            None,
        )
        .await
        .unwrap()
    else {
        panic!("expected Navigated");
    };
    assert_eq!(same_doc.url, "https://public.example/loaded#section");
    assert_eq!(
        launcher_loader.last_transport().waited_loaders().len(),
        1,
        "same-document navigation must not wait on a new loader"
    );

    // 4. Staying on `about:blank` without `errorText` must NOT report success.
    let launcher_blank = Arc::new(MockLauncher::new(MockPage {
        url: "about:blank".into(),
        origin: String::new(),
        stay_blank_on_navigate: true,
        ..MockPage::default()
    }));
    let mgr_blank = BrowserManager::with_parts(
        dir.path().join("profiles-blank"),
        BrowserPolicy::default(),
        Arc::clone(&launcher_blank) as Arc<dyn BrowserLauncher>,
        None,
    );
    let blank_err = mgr_blank
        .handle(
            BrowserRequest::OpenAndNavigate {
                url: "https://public.example/never-loaded".into(),
            },
            Arc::clone(&net),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(blank_err.code, HostErrorCode::Network);
    assert!(blank_err.message.contains("about:blank"));
}

/// Finding 4: Typing and secret injection reject disabled, hidden, read-only,
/// non-editable, or unfocusable targets without ever issuing `Input.insertText`.
#[tokio::test]
async fn type_and_fill_secret_reject_disabled_hidden_readonly_and_unfocusable_targets() {
    // Verify the emitted JS enforces visibility, disabled, readonly, editability,
    // and confirms `deepActiveElement() !== el` BEFORE clearing or succeeding.
    let script = focus_input_script("#billing-address", true).unwrap();
    let active_check_pos = script.find("deepActiveElement() !== el").unwrap();
    let clear_pos = script.find("el.value = ''").unwrap();
    assert!(
        active_check_pos < clear_pos,
        "focus_input_script must verify active focus before clearing the field"
    );
    assert!(script.contains("isVisible"));
    assert!(script.contains("isDisabled"));
    assert!(script.contains("readOnly"));

    let dir = tempfile::tempdir().unwrap();
    let net: Arc<dyn Net> = Arc::new(MockNet::public(&["example.org"]));

    for (label, outcome, expected_code) in [
        (
            "disabled",
            MockFocusOutcome::Disabled,
            HostErrorCode::Conflict,
        ),
        (
            "hidden",
            MockFocusOutcome::NotVisible,
            HostErrorCode::Conflict,
        ),
        (
            "readonly",
            MockFocusOutcome::ReadOnly,
            HostErrorCode::Conflict,
        ),
        (
            "not_editable",
            MockFocusOutcome::NotEditable,
            HostErrorCode::Conflict,
        ),
        (
            "not_focused",
            MockFocusOutcome::NotFocused,
            HostErrorCode::Conflict,
        ),
        (
            "not_found",
            MockFocusOutcome::NotFound,
            HostErrorCode::NotFound,
        ),
    ] {
        let launcher = Arc::new(MockLauncher::new(MockPage {
            focus_outcome: outcome,
            ..MockPage::default()
        }));
        let manager = BrowserManager::with_parts(
            dir.path().join(format!("profiles-{label}")),
            BrowserPolicy::default(),
            Arc::clone(&launcher) as Arc<dyn BrowserLauncher>,
            None,
        );
        let HostReply::Browser(BrowserReply::SessionOpened(info)) = manager
            .handle(BrowserRequest::OpenSession, Arc::clone(&net), None)
            .await
            .unwrap()
        else {
            panic!("expected SessionOpened");
        };
        let err = manager
            .handle(
                BrowserRequest::Type {
                    session_id: info.session_id,
                    selector: "#billing-address".into(),
                    text: "123 Main St".into(),
                    clear_first: true,
                },
                Arc::clone(&net),
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, expected_code, "{label}: {err:?}");
        let commands = launcher.last_transport().recorded_commands();
        assert!(
            !commands.iter().any(|(m, _)| m == "Input.insertText"),
            "{label}: Input.insertText must NEVER be sent when target cannot take focus"
        );
    }
}

/// Finding 5: Loading Stripe.js on an ordinary product page must not halt
/// storefront browsing, while actual checkouts (hosted origin, card inputs,
/// Stripe Elements iframes, or Stripe.js on a checkout page) still halt.
#[tokio::test]
async fn stripe_script_on_product_page_allows_browsing_while_real_checkout_halts() {
    // Storefront product page loading Stripe.js site-wide must NOT halt.
    for marker in [
        "script:https://js.stripe.com/v3/",
        "https://js.stripe.com/v3/",
    ] {
        let product = PageSignals {
            url: "https://shop.example/products/mechanical-keyboard",
            title: "Mechanical Keyboard — Shop",
            text: "Tactile switches, $129.00. Add to cart.",
            markers: &[marker.into()],
        };
        assert_eq!(
            detect_stop_reason(&product),
            None,
            "product page with `{marker}` must not halt browsing"
        );
    }

    // Referrer query string naming a checkout host must NOT trigger hosted checkout.
    let article = PageSignals {
        url: "https://blog.example/post?ref=checkout.stripe.com",
        title: "Engineering Blog",
        text: "How hosted checkouts work.",
        markers: &[],
    };
    assert_eq!(detect_stop_reason(&article), None);

    // Real checkouts MUST still halt with PaymentApprovalRequired.
    for (name, signals) in [
        (
            "Stripe.js on checkout URL",
            PageSignals {
                url: "https://shop.example/checkout",
                title: "Checkout",
                text: "Order summary $129.00",
                markers: &["script:https://js.stripe.com/v3/".into()],
            },
        ),
        (
            "Stripe Elements card iframe",
            PageSignals {
                url: "https://shop.example/order",
                title: "Order",
                text: "Total $129.00",
                markers: &[
                    "iframe:https://js.stripe.com/v3/elements-inner-card-abc123.html".into(),
                ],
            },
        ),
        (
            "Credit card input controls",
            PageSignals {
                url: "https://shop.example/order",
                title: "Order",
                text: "Enter details",
                markers: &["INPUT  cc-number card".into()],
            },
        ),
        (
            "Hosted Stripe Checkout origin",
            PageSignals {
                url: "https://checkout.stripe.com/c/pay/cs_test_123",
                title: "Stripe",
                text: "Pay",
                markers: &[],
            },
        ),
    ] {
        let detected = detect_stop_reason(&signals);
        assert_eq!(
            detected.as_ref().map(|(r, _)| *r),
            Some(BrowserStopReason::PaymentApprovalRequired),
            "{name}: {detected:?}"
        );
    }

    // End-to-end click on "Add to cart" succeeds on a product page with Stripe.js.
    let dir = tempfile::tempdir().unwrap();
    let net: Arc<dyn Net> = Arc::new(MockNet::public(&["shop.example"]));
    let launcher = Arc::new(MockLauncher::new(MockPage {
        url: "https://shop.example/products/widget".into(),
        origin: "https://shop.example".into(),
        title: "Widget — Shop".into(),
        text: "Great widget. Add to cart.".into(),
        markers: vec!["script:https://js.stripe.com/v3/".into()],
        ..MockPage::default()
    }));
    let manager = BrowserManager::with_parts(
        dir.path().join("profiles"),
        BrowserPolicy::default(),
        Arc::clone(&launcher) as Arc<dyn BrowserLauncher>,
        None,
    );
    let HostReply::Browser(BrowserReply::Navigated(nav)) = manager
        .handle(
            BrowserRequest::OpenAndNavigate {
                url: "https://shop.example/products/widget".into(),
            },
            Arc::clone(&net),
            None,
        )
        .await
        .unwrap()
    else {
        panic!("expected Navigated");
    };
    assert_eq!(nav.stop_reason, None);
    let HostReply::Browser(BrowserReply::Acted(acted)) = manager
        .handle(
            BrowserRequest::Click {
                session_id: nav.session_id,
                selector: "#add-to-cart".into(),
            },
            Arc::clone(&net),
            None,
        )
        .await
        .unwrap()
    else {
        panic!("expected Acted");
    };
    assert_eq!(acted.stop_reason, None);
}

/// Finding 6: Browser clicks target the first visible matching control and
/// refuse hidden-only or disabled controls instead of reporting false success.
#[tokio::test]
async fn click_skips_hidden_matches_and_refuses_hidden_or_disabled_controls() {
    let script = click_element_script("button.save").unwrap();
    assert!(script.contains("document.querySelectorAll"));
    assert!(script.contains("matches.find(isVisible)"));
    assert!(script.contains("isDisabled(el)"));

    let dir = tempfile::tempdir().unwrap();
    let net: Arc<dyn Net> = Arc::new(MockNet::public(&["example.org"]));

    for (label, outcome, expected_code) in [
        (
            "hidden_only",
            MockClickOutcome::NotVisible,
            HostErrorCode::Conflict,
        ),
        (
            "disabled",
            MockClickOutcome::Disabled,
            HostErrorCode::Conflict,
        ),
        (
            "not_found",
            MockClickOutcome::NotFound,
            HostErrorCode::NotFound,
        ),
    ] {
        let launcher = Arc::new(MockLauncher::new(MockPage {
            click_outcome: outcome,
            ..MockPage::default()
        }));
        let manager = BrowserManager::with_parts(
            dir.path().join(format!("profiles-{label}")),
            BrowserPolicy::default(),
            Arc::clone(&launcher) as Arc<dyn BrowserLauncher>,
            None,
        );
        let HostReply::Browser(BrowserReply::SessionOpened(info)) = manager
            .handle(BrowserRequest::OpenSession, Arc::clone(&net), None)
            .await
            .unwrap()
        else {
            panic!("expected SessionOpened");
        };
        let err = manager
            .handle(
                BrowserRequest::Click {
                    session_id: info.session_id,
                    selector: "button.save".into(),
                },
                Arc::clone(&net),
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, expected_code, "{label}: {err:?}");
    }
}

/// Finding 7 & Finding 8: `ChromiumLauncher` uses private `--remote-debugging-pipe`
/// (never exposing a DevTools TCP port), and `PipeCdpTransport` intercepts EVERY
/// document redirect, subresource, and child target via CDP `Fetch.enable` BEFORE
/// Chromium connects, failing private destinations with `BlockedByClient`.
#[tokio::test]
async fn pipe_cdp_transport_uses_private_pipe_and_blocks_private_redirects_and_subresources() {
    // 1. Verify Chromium launch args NEVER expose a DevTools TCP listener.
    let args = chromium_launch_args(Path::new("/tmp/a206-profile"));
    assert!(args.iter().any(|a| a == "--remote-debugging-pipe"));
    assert!(
        !args.iter().any(|a| a.starts_with("--remote-debugging-port")
            || a.starts_with("--remote-debugging-address")),
        "Chromium must never open an unauthenticated DevTools TCP listener: {args:?}"
    );

    // 2. Unit-test `validate_intercepted_request_url` directly.
    let policy = BrowserPolicy::default();
    let net: Arc<dyn Net> = Arc::new(
        MockNet::public(&["public.example", "cdn.public.example"])
            .with_ip("internal.example", IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5))),
    );
    assert!(
        validate_intercepted_request_url(
            "https://public.example/app.js",
            "Script",
            &policy,
            net.as_ref()
        )
        .await
        .is_ok()
    );
    assert!(
        validate_intercepted_request_url(
            "data:image/svg+xml,<svg/>",
            "Image",
            &policy,
            net.as_ref()
        )
        .await
        .is_ok()
    );
    assert!(matches!(
        validate_intercepted_request_url(
            "data:text/html,<h1>x</h1>",
            "Document",
            &policy,
            net.as_ref()
        )
        .await,
        Err(BrowserError::DisallowedScheme)
    ));
    assert!(matches!(
        validate_intercepted_request_url(
            "http://127.0.0.1:8080/admin",
            "Document",
            &policy,
            net.as_ref()
        )
        .await,
        Err(BrowserError::PrivateAddress)
    ));
    assert!(matches!(
        validate_intercepted_request_url(
            "http://169.254.169.254/latest/meta-data/",
            "Image",
            &policy,
            net.as_ref()
        )
        .await,
        Err(BrowserError::PrivateAddress)
    ));
    assert!(matches!(
        validate_intercepted_request_url(
            "https://internal.example/api",
            "XHR",
            &policy,
            net.as_ref()
        )
        .await,
        Err(BrowserError::PrivateAddress)
    ));
    assert!(matches!(
        validate_intercepted_request_url(
            "ws://127.0.0.1:9000/ws",
            "WebSocket",
            &policy,
            net.as_ref()
        )
        .await,
        Err(BrowserError::PrivateAddress)
    ));

    // 3. Drive real `PipeCdpTransport` over in-memory NUL-framed pipes.
    let (gw_to_chrome_tx, gw_to_chrome_rx) = tokio::io::duplex(64 * 1024);
    let (chrome_to_gw_tx, chrome_to_gw_rx) = tokio::io::duplex(64 * 1024);

    let mock_chrome = tokio::spawn(async move {
        let mut reader = BufReader::new(gw_to_chrome_rx);
        let mut writer = chrome_to_gw_tx;
        let mut seen: Vec<serde_json::Value> = Vec::new();

        async fn read_msg(
            reader: &mut BufReader<tokio::io::DuplexStream>,
        ) -> Option<serde_json::Value> {
            let mut buf = Vec::new();
            let n = reader.read_until(0, &mut buf).await.ok()?;
            if n == 0 {
                return None;
            }
            if buf.last() == Some(&0) {
                buf.pop();
            }
            serde_json::from_slice(&buf).ok()
        }

        async fn send_msg(writer: &mut tokio::io::DuplexStream, msg: &serde_json::Value) {
            let bytes = serde_json::to_vec(msg).unwrap();
            writer.write_all(&bytes).await.unwrap();
            writer.write_all(&[0u8]).await.unwrap();
            writer.flush().await.unwrap();
        }

        // Handle startup handshake: Target.getTargets -> attach -> setAutoAttach -> enables.
        while let Some(cmd) = read_msg(&mut reader).await {
            let id = cmd["id"].as_u64().unwrap();
            let method = cmd["method"].as_str().unwrap().to_owned();
            seen.push(cmd.clone());
            let result = match method.as_str() {
                "Target.getTargets" => serde_json::json!({
                    "targetInfos": [{ "targetId": "page-1", "type": "page" }]
                }),
                "Target.attachToTarget" => serde_json::json!({ "sessionId": "sess-main" }),
                _ => serde_json::json!({}),
            };
            send_msg(
                &mut writer,
                &serde_json::json!({ "id": id, "result": result }),
            )
            .await;
            if method == "Log.enable" {
                break;
            }
        }

        // Simulate:
        // (a) public page redirect to private 127.0.0.1
        // (b) subresource image to cloud metadata 169.254.169.254
        // (c) public subresource script to cdn.public.example
        // (d) new child iframe target waiting for debugger
        for event in [
            serde_json::json!({
                "sessionId": "sess-main",
                "method": "Fetch.requestPaused",
                "params": {
                    "requestId": "req-redir-priv",
                    "request": { "url": "http://127.0.0.1:8080/admin" },
                    "resourceType": "Document",
                }
            }),
            serde_json::json!({
                "sessionId": "sess-main",
                "method": "Fetch.requestPaused",
                "params": {
                    "requestId": "req-sub-meta",
                    "request": { "url": "http://169.254.169.254/latest/meta-data/" },
                    "resourceType": "Image",
                }
            }),
            serde_json::json!({
                "sessionId": "sess-main",
                "method": "Fetch.requestPaused",
                "params": {
                    "requestId": "req-sub-pub",
                    "request": { "url": "https://cdn.public.example/app.js" },
                    "resourceType": "Script",
                }
            }),
            serde_json::json!({
                "method": "Target.attachedToTarget",
                "params": {
                    "sessionId": "sess-iframe-1",
                    "waitingForDebugger": true,
                }
            }),
        ] {
            send_msg(&mut writer, &event).await;
        }

        // Collect the 5 expected responses from the gateway:
        // 3 Fetch decisions + Fetch.enable + Runtime.runIfWaitingForDebugger for child target.
        for _ in 0..5 {
            let cmd = read_msg(&mut reader).await.expect("expected CDP response");
            let id = cmd["id"].as_u64().unwrap();
            seen.push(cmd);
            send_msg(&mut writer, &serde_json::json!({ "id": id, "result": {} })).await;
        }
        seen
    });

    let transport = PipeCdpTransport::start(
        chrome_to_gw_rx,
        gw_to_chrome_tx,
        None,
        policy,
        Arc::clone(&net),
    )
    .await
    .unwrap();
    let seen = mock_chrome.await.unwrap();
    transport.close().await;

    // Verify Fetch.enable was activated on the main session during startup.
    assert!(
        seen.iter()
            .any(|c| { c["method"] == "Fetch.enable" && c["sessionId"] == "sess-main" })
    );
    // Verify private redirect and metadata subresource were FAILED with BlockedByClient.
    assert!(seen.iter().any(|c| {
        c["method"] == "Fetch.failRequest"
            && c["params"]["requestId"] == "req-redir-priv"
            && c["params"]["errorReason"] == "BlockedByClient"
    }));
    assert!(seen.iter().any(|c| {
        c["method"] == "Fetch.failRequest"
            && c["params"]["requestId"] == "req-sub-meta"
            && c["params"]["errorReason"] == "BlockedByClient"
    }));
    // Verify public subresource was CONTINUED.
    assert!(seen.iter().any(|c| {
        c["method"] == "Fetch.continueRequest" && c["params"]["requestId"] == "req-sub-pub"
    }));
    // Verify auto-attached child target gets Fetch.enable BEFORE resuming execution.
    let child_fetch_idx = seen
        .iter()
        .position(|c| c["method"] == "Fetch.enable" && c["sessionId"] == "sess-iframe-1")
        .expect("child target must enable Fetch interception");
    let child_resume_idx = seen
        .iter()
        .position(|c| {
            c["method"] == "Runtime.runIfWaitingForDebugger" && c["sessionId"] == "sess-iframe-1"
        })
        .expect("child target must resume after Fetch.enable");
    assert!(child_fetch_idx < child_resume_idx);
    // And verify the transport recorded the blocked Document error as PrivateAddress.
    assert!(matches!(
        transport.take_blocked_document_error(),
        Some(BrowserError::PrivateAddress)
    ));
}

/// Finding 7 (end-to-end): When pre-request interception blocks a redirect to a
/// private destination, `navigate` reports `Denied` (`PrivateAddress`).
#[tokio::test]
async fn blocked_private_redirect_during_navigate_returns_denied() {
    let dir = tempfile::tempdir().unwrap();
    let net: Arc<dyn Net> = Arc::new(MockNet::public(&["public.example"]));
    let launcher = Arc::new(MockLauncher::new(MockPage {
        url: "about:blank".into(),
        origin: String::new(),
        nav_error_text: Some("net::ERR_BLOCKED_BY_CLIENT".into()),
        blocked_document_private: true,
        ..MockPage::default()
    }));
    let manager = BrowserManager::with_parts(
        dir.path().join("profiles"),
        BrowserPolicy::default(),
        Arc::clone(&launcher) as Arc<dyn BrowserLauncher>,
        None,
    );
    let err = manager
        .handle(
            BrowserRequest::OpenAndNavigate {
                url: "https://public.example/redirect-to-loopback".into(),
            },
            Arc::clone(&net),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, HostErrorCode::Denied);
    assert!(err.message.contains("private"));
    assert_eq!(manager.session_count(), 0);
}

/// Finding 9: When a checkout or CAPTCHA appears dynamically AFTER the last
/// navigation/snapshot, `Click`, `Type`, and `FillSecret` re-inspect the live
/// page BEFORE acting and refuse the action without touching the page.
#[tokio::test]
async fn live_gate_recheck_blocks_click_type_and_fill_secret_when_checkout_appears_dynamically() {
    let dir = tempfile::tempdir().unwrap();
    let net: Arc<dyn Net> = Arc::new(MockNet::public(&["shop.example"]));

    // 1. Dynamic checkout appears after navigation before Click.
    let launcher = Arc::new(MockLauncher::new(MockPage {
        url: "https://shop.example/cart".into(),
        origin: "https://shop.example".into(),
        title: "Shopping Cart".into(),
        text: "1 item in cart.".into(),
        markers: vec![],
        ..MockPage::default()
    }));
    let manager = BrowserManager::with_parts(
        dir.path().join("profiles-click"),
        BrowserPolicy::default(),
        Arc::clone(&launcher) as Arc<dyn BrowserLauncher>,
        None,
    );
    let HostReply::Browser(BrowserReply::Navigated(nav)) = manager
        .handle(
            BrowserRequest::OpenAndNavigate {
                url: "https://shop.example/cart".into(),
            },
            Arc::clone(&net),
            None,
        )
        .await
        .unwrap()
    else {
        panic!("expected Navigated");
    };
    assert_eq!(nav.stop_reason, None);

    // Mutate page in place to simulate a dynamic SPA checkout modal appearing
    // with NO intervening navigate/snapshot call.
    {
        let transport = launcher.last_transport();
        let mut page = transport.page.lock().unwrap();
        page.url = "https://shop.example/checkout".into();
        page.title = "Checkout".into();
        page.text = "Complete purchase — Pay now".into();
        page.markers = vec!["INPUT  cc-number card".into()];
    }

    let click_err = manager
        .handle(
            BrowserRequest::Click {
                session_id: nav.session_id.clone(),
                selector: "#pay-now".into(),
            },
            Arc::clone(&net),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(click_err.code, HostErrorCode::Denied);
    assert!(click_err.message.contains("payment_approval_required"));
    let commands = launcher.last_transport().recorded_commands();
    assert!(
        !commands.iter().any(|(m, p)| {
            m == "Runtime.evaluate"
                && p.get("expression")
                    .and_then(|v| v.as_str())
                    .is_some_and(|e| e.contains("el.click()"))
        }),
        "click script must NEVER execute when live checkout gate is detected"
    );

    // 2. Dynamic checkout appears before Type -> refused before Input.insertText.
    let launcher_type = Arc::new(MockLauncher::new(MockPage {
        url: "https://shop.example/cart".into(),
        origin: "https://shop.example".into(),
        title: "Shopping Cart".into(),
        text: "1 item in cart.".into(),
        markers: vec![],
        ..MockPage::default()
    }));
    let mgr_type = BrowserManager::with_parts(
        dir.path().join("profiles-type"),
        BrowserPolicy::default(),
        Arc::clone(&launcher_type) as Arc<dyn BrowserLauncher>,
        None,
    );
    let HostReply::Browser(BrowserReply::Navigated(nav2)) = mgr_type
        .handle(
            BrowserRequest::OpenAndNavigate {
                url: "https://shop.example/cart".into(),
            },
            Arc::clone(&net),
            None,
        )
        .await
        .unwrap()
    else {
        panic!("expected Navigated");
    };
    {
        let transport = launcher_type.last_transport();
        let mut page = transport.page.lock().unwrap();
        page.markers = vec!["INPUT  cc-number card".into()];
    }
    let type_err = mgr_type
        .handle(
            BrowserRequest::Type {
                session_id: nav2.session_id,
                selector: "#card".into(),
                text: "4242".into(),
                clear_first: false,
            },
            Arc::clone(&net),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(type_err.code, HostErrorCode::Denied);
    assert!(type_err.message.contains("payment_approval_required"));
    assert!(
        !launcher_type
            .last_transport()
            .recorded_commands()
            .iter()
            .any(|(m, _)| m == "Input.insertText")
    );

    // 3. Dynamic CAPTCHA appears before FillSecret -> refused before broker or insertText.
    let broker = Arc::new(MockSecretBroker {
        allowed_origin: "https://shop.example".into(),
        credential_name: "shop_pw".into(),
        secret_value: "secret-val".into(),
        invocations: Mutex::new(vec![]),
    });
    let launcher_secret = Arc::new(MockLauncher::new(MockPage {
        url: "https://shop.example/login".into(),
        origin: "https://shop.example".into(),
        title: "Sign in".into(),
        text: "Enter password".into(),
        markers: vec![],
        ..MockPage::default()
    }));
    let mgr_secret = BrowserManager::with_parts(
        dir.path().join("profiles-secret"),
        BrowserPolicy::default(),
        Arc::clone(&launcher_secret) as Arc<dyn BrowserLauncher>,
        Some(Arc::clone(&broker) as Arc<dyn BrowserSecretBroker>),
    );
    let HostReply::Browser(BrowserReply::Navigated(nav3)) = mgr_secret
        .handle(
            BrowserRequest::OpenAndNavigate {
                url: "https://shop.example/login".into(),
            },
            Arc::clone(&net),
            None,
        )
        .await
        .unwrap()
    else {
        panic!("expected Navigated");
    };
    {
        let transport = launcher_secret.last_transport();
        let mut page = transport.page.lock().unwrap();
        page.markers = vec!["script:https://challenges.cloudflare.com/turnstile/v0/api.js".into()];
    }
    let secret_err = mgr_secret
        .handle(
            BrowserRequest::FillSecret {
                session_id: nav3.session_id,
                origin: "https://shop.example".into(),
                selector: "#password".into(),
                credential_name: "shop_pw".into(),
            },
            Arc::clone(&net),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(secret_err.code, HostErrorCode::Denied);
    assert!(secret_err.message.contains("captcha_required"));
    assert!(broker.invocations.lock().unwrap().is_empty());
    assert!(
        !launcher_secret
            .last_transport()
            .recorded_commands()
            .iter()
            .any(|(m, _)| m == "Input.insertText")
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
    let net: Arc<dyn Net> = Arc::new(MockNet::public(&["protected.example"]));
    let launcher = Arc::new(MockLauncher::new(MockPage {
        url: "https://protected.example/gate".into(),
        origin: "https://protected.example".into(),
        title: "Just a moment...".into(),
        text: "Verify you are human".into(),
        markers: vec!["https://challenges.cloudflare.com/turnstile/v0/api.js".into()],
        ..MockPage::default()
    }));
    let manager = BrowserManager::with_parts(
        dir.path().join("profiles"),
        BrowserPolicy::default(),
        Arc::clone(&launcher) as Arc<dyn BrowserLauncher>,
        None,
    );

    let HostReply::Browser(BrowserReply::SessionOpened(info)) = manager
        .handle(BrowserRequest::OpenSession, Arc::clone(&net), None)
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
            Arc::clone(&net),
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
            Arc::clone(&net),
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
            Arc::clone(&net),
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
        ..MockPage::default()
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
