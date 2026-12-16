//! Fetch host calls against a fake network: DNS answers and responses are
//! scripted, and nothing leaves the process.
use super::*;
use crate::network::{Net, Pending};
use a206_extensions::abi::{WebResult, WebResults, WebSearchRequest};
use sha2::Digest;
use std::{collections::HashMap, net::SocketAddr};

/// A scripted response: status, headers and body.
type Scripted = (u16, Vec<(&'static str, String)>, Vec<u8>);

#[derive(Default)]
struct FakeNet {
    dns: HashMap<String, Vec<std::net::IpAddr>>,
    routes: HashMap<String, Scripted>,
    /// Every host resolved and URL requested, in order.
    seen: Mutex<Vec<String>>,
}
impl Net for FakeNet {
    fn resolve<'a>(&'a self, host: &'a str) -> Pending<'a, std::io::Result<Vec<SocketAddr>>> {
        self.seen.lock().unwrap().push(format!("resolve {host}"));
        let answers = self
            .dns
            .get(host)
            .map(|ips| ips.iter().map(|ip| SocketAddr::new(*ip, 443)).collect());
        Box::pin(async move {
            answers.ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
        })
    }
    fn get<'a>(
        &'a self,
        url: &'a url::Url,
        _host: &'a str,
        answers: &'a [SocketAddr],
    ) -> Pending<'a, Result<reqwest::Response, reqwest::Error>> {
        assert!(
            answers
                .iter()
                .all(|a| crate::network::public_address(a.ip()))
        );
        self.seen.lock().unwrap().push(format!("get {url}"));
        let (status, headers, body) =
            self.routes
                .get(url.as_str())
                .cloned()
                .unwrap_or((404, vec![], vec![]));
        Box::pin(async move {
            let mut response = http::Response::builder().status(status);
            for (name, value) in headers {
                response = response.header(name, value);
            }
            Ok(reqwest::Response::from(response.body(body).unwrap()))
        })
    }
}

fn host() -> String {
    format!("{}.example", uuid::Uuid::new_v4().simple())
}
fn public() -> std::net::IpAddr {
    // TEST-NET addresses are reserved; this one is globally routable and
    // only ever handed to the fake.
    "8.8.8.8".parse().unwrap()
}
/// Fetch host calls for an extension declaring `hosts`, granted `network`
/// when `granted`.
fn fetch_calls(
    store: &Arc<Mutex<Store>>,
    net: FakeNet,
    hosts: &[String],
    granted: bool,
) -> (HostCalls, Arc<FakeNet>) {
    let grant: &[Capability] = if granted { &[Capability::Network] } else { &[] };
    let mut calls = host_calls(store, None, grant);
    if let Some(plugin) = store
        .lock()
        .unwrap()
        .state
        .plugins
        .iter_mut()
        .find(|p| p.id == calls.extension)
    {
        plugin.granted = grant.iter().copied().collect();
    }
    let net = Arc::new(net);
    calls.hosts = hosts.to_vec();
    calls.net = Arc::clone(&net) as Arc<dyn Net>;
    (calls, net)
}
fn fetch(url: &str) -> HostRequest {
    HostRequest::Fetch { url: url.into() }
}

#[tokio::test]
async fn fetch_needs_the_grant_and_a_declared_host() {
    let (_dir, store) = store();
    let (allowed, other) = (host(), host());
    let mut net = FakeNet::default();
    net.dns.insert(allowed.clone(), vec![public()]);
    net.dns.insert(other.clone(), vec![public()]);
    let (mut denied, seen) = fetch_calls(&store, net, std::slice::from_ref(&allowed), false);
    assert_eq!(
        code(denied.handle(fetch(&format!("https://{allowed}/"))).await),
        Some(HostErrorCode::Denied)
    );
    assert!(seen.seen.lock().unwrap().is_empty());

    let mut net = FakeNet::default();
    net.dns.insert(other.clone(), vec![public()]);
    let (mut granted, seen) = fetch_calls(&store, net, &[allowed], true);
    assert_eq!(
        code(granted.handle(fetch(&format!("https://{other}/"))).await),
        Some(HostErrorCode::Denied)
    );
    // Refused before any lookup or connection.
    assert!(seen.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn fetch_refuses_private_addresses_insecure_urls_and_undeclared_redirects() {
    let (_dir, store) = store();
    let (internal, start, elsewhere, rebinding) = (host(), host(), host(), host());
    let mut net = FakeNet::default();
    net.dns
        .insert(internal.clone(), vec!["10.0.0.1".parse().unwrap()]);
    net.dns.insert(start.clone(), vec![public()]);
    net.dns.insert(
        rebinding.clone(),
        vec![public(), "127.0.0.1".parse().unwrap()],
    );
    net.dns.insert(elsewhere.clone(), vec![public()]);
    let location = |to: &str| vec![("location", format!("https://{to}/next"))];
    net.routes.insert(
        format!("https://{start}/out"),
        (302, location(&elsewhere), vec![]),
    );
    net.routes.insert(
        format!("https://{start}/in"),
        (301, location(&internal), vec![]),
    );
    let declared = [internal.clone(), start.clone(), rebinding.clone()];
    let (mut calls, seen) = fetch_calls(&store, net, &declared, true);
    for (url, expected) in [
        (format!("https://{internal}/"), HostErrorCode::Denied),
        (format!("https://{rebinding}/"), HostErrorCode::Denied),
        (format!("https://{start}/out"), HostErrorCode::Denied),
        (format!("https://{start}/in"), HostErrorCode::Denied),
        (format!("http://{start}/"), HostErrorCode::Invalid),
        (
            format!("https://user:pass@{start}/"),
            HostErrorCode::Invalid,
        ),
        (format!("https://{start}:8443/"), HostErrorCode::Invalid),
        ("not a url".to_string(), HostErrorCode::Invalid),
    ] {
        assert_eq!(
            code(calls.handle(fetch(&url)).await),
            Some(expected),
            "{url}"
        );
    }
    let seen = seen.seen.lock().unwrap();
    assert!(!seen.iter().any(|s| s.contains(&elsewhere)), "{seen:?}");
    assert!(
        !seen
            .iter()
            .any(|s| s.starts_with("get") && (s.contains(&internal) || s.contains(&rebinding))),
        "{seen:?}"
    );
}

#[tokio::test]
async fn fetch_returns_any_status_and_bounds_the_body() {
    let (_dir, store) = store();
    let site = host();
    let body = uuid::Uuid::new_v4().to_string().into_bytes();
    let big = vec![b'x'; crate::extension_host::fetch::MAX_FETCH + 1];
    let mut net = FakeNet::default();
    net.dns.insert(site.clone(), vec![public()]);
    let text = vec![("content-type", "text/plain; charset=utf-8".to_string())];
    net.routes.insert(
        format!("https://{site}/a"),
        (302, vec![("location", "/b".into())], vec![]),
    );
    net.routes.insert(
        format!("https://{site}/b"),
        (404, text.clone(), body.clone()),
    );
    net.routes
        .insert(format!("https://{site}/big"), (200, vec![], big.clone()));
    // Not a redirect, despite the 3xx code: there is nothing to follow.
    net.routes
        .insert(format!("https://{site}/same"), (304, vec![], vec![]));
    let (mut calls, _) = fetch_calls(
        &store,
        net,
        &[a206_extensions::manifest::ANY_HOST.into()],
        true,
    );
    assert_eq!(
        calls.handle(fetch(&format!("https://{site}/a"))).await,
        HostReply::Fetched(a206_extensions::abi::FetchResponse {
            status: 404,
            content_type: Some(text[0].1.clone()),
            body: body.into(),
            truncated: false,
            redirected: true,
        })
    );
    let HostReply::Fetched(cut) = calls.handle(fetch(&format!("https://{site}/big"))).await else {
        panic!("fetch failed");
    };
    assert!(cut.truncated);
    assert_eq!(cut.body.len(), crate::extension_host::fetch::MAX_FETCH);
    assert_eq!(cut.content_type, None);
    assert!(!cut.redirected);
    let HostReply::Fetched(unchanged) = calls.handle(fetch(&format!("https://{site}/same"))).await
    else {
        panic!("fetch failed");
    };
    assert_eq!(unchanged.status, 304);
}

#[tokio::test]
async fn web_fetch_needs_web_and_reaches_any_public_host() {
    let (_dir, store) = store();
    let (site, private) = (host(), host());
    let mut net = FakeNet::default();
    net.dns.insert(site.clone(), vec![public()]);
    net.dns
        .insert(private.clone(), vec!["10.0.0.1".parse().unwrap()]);
    let page = format!("https://{site}/page");
    net.routes
        .insert(page.clone(), (200, vec![], b"hello".to_vec()));
    let net = Arc::new(net);
    // The bundled web extension declares no hosts: `web` reaches any.
    let web = |granted: &[Capability]| {
        let mut calls = calls_for(WEB_EXTENSION, &store, None, granted);
        grant(&store, WEB_EXTENSION, granted);
        calls.net = Arc::clone(&net) as Arc<dyn Net>;
        calls
    };
    let web_fetch = |url: &str| HostRequest::WebFetch { url: url.into() };

    let HostReply::Fetched(fetched) = web(&[Capability::Web]).handle(web_fetch(&page)).await else {
        panic!("a public page is fetched under `web`");
    };
    assert_eq!(
        (fetched.status, fetched.body.as_slice()),
        (200, &b"hello"[..])
    );
    // The guard still refuses a private address.
    assert_eq!(
        code(
            web(&[Capability::Web])
                .handle(web_fetch(&format!("https://{private}/")))
                .await
        ),
        Some(HostErrorCode::Denied)
    );
    // Without `web` nothing is requested, and `network` with no declared
    // host does not stand in for it.
    let before = net.seen.lock().unwrap().len();
    for grant in [&[][..], &[Capability::Network]] {
        assert_eq!(
            code(web(grant).handle(web_fetch(&page)).await),
            Some(HostErrorCode::Denied)
        );
    }
    assert_eq!(net.seen.lock().unwrap().len(), before);
}

/// A searcher that records whom each search was for.
#[derive(Default)]
struct FakeSearcher {
    seen: Mutex<Vec<(WebSearchRequest, Option<a206_broker::UseFor>)>>,
}
impl crate::search_tool::WebSearcher for FakeSearcher {
    fn services(&self) -> Vec<a206_core::web_search::SearchConfig> {
        Vec::new()
    }
    fn search(
        &self,
        request: WebSearchRequest,
        on_behalf: Option<a206_broker::UseFor>,
    ) -> futures_util::future::BoxFuture<'_, crate::search_tool::Result<WebResults>> {
        let service = request.service.clone();
        self.seen.lock().unwrap().push((request, on_behalf));
        Box::pin(async move {
            match service.as_deref() {
                Some("missing") => Err(crate::search_tool::SearchToolError::NoServices),
                Some("malformed") => Err(crate::search_tool::SearchToolError::Malformed {
                    service: "brave".into(),
                    source: serde_json::from_str::<serde_json::Value>("{").unwrap_err(),
                }),
                _ => Ok(WebResults {
                    service: "brave".into(),
                    results: vec![WebResult {
                        url: "https://example.com/".into(),
                        ..Default::default()
                    }],
                }),
            }
        })
    }
}

#[tokio::test]
async fn only_the_bundled_web_extension_searches_and_it_names_the_agent() {
    let (_dir, store) = store();
    let searcher = Arc::new(FakeSearcher::default());
    let use_for = a206_broker::UseFor {
        agent: "researcher".into(),
        conversation: uuid::Uuid::new_v4(),
        ticket: None,
    };
    let search = |service: Option<&str>| {
        HostRequest::WebSearch(WebSearchRequest {
            query: "rust".into(),
            service: service.map(str::to_owned),
            ..Default::default()
        })
    };
    let web = || {
        let mut calls = calls_for(WEB_EXTENSION, &store, None, &[Capability::Web]);
        calls.searcher = Some(Arc::clone(&searcher) as Arc<dyn crate::search_tool::WebSearcher>);
        calls.use_for = Some(use_for.clone());
        calls
    };

    let HostReply::WebResults(found) = web().handle(search(None)).await else {
        panic!("the bundled web extension searches");
    };
    assert_eq!(found.results[0].url, "https://example.com/");
    assert_eq!(searcher.seen.lock().unwrap()[0].1.as_ref(), Some(&use_for));
    // The searcher's failure reaches the guest with its kind, and the
    // gateway keeps its own report for the client.
    let mut failing = web();
    assert_eq!(
        code(failing.handle(search(Some("missing"))).await),
        Some(HostErrorCode::NotFound)
    );
    let kept = failing.last_report.take().expect("the search's report");
    assert_eq!(kept.kind, a206_core::ErrorKind::NotFound);
    assert!(kept.message.contains("Connections"), "{}", kept.message);
    let cause = HostCause {
        failure: failing.last_failure.take().unwrap(),
        report: Some(kept),
    };
    assert_eq!(
        crate::error::report(&ExtensionError::Guest {
            code: "x".into(),
            message: "x".into(),
            cause: Some(Box::new(cause)),
        })
        .kind,
        a206_core::ErrorKind::NotFound
    );
    // A host failure without a report is classified by its own code.
    let bare = ExtensionError::Guest {
        code: "x".into(),
        message: "x".into(),
        cause: Some(Box::new(HostCause {
            failure: failure(HostErrorCode::Invalid, "not https"),
            report: None,
        })),
    };
    assert_eq!(
        crate::error::report(&bare).kind,
        a206_core::ErrorKind::InvalidRequest
    );
    // A service's malformed answer stays a protocol error with its cause,
    // whatever code the guest heard.
    let mut malformed = web();
    malformed.handle(search(Some("malformed"))).await;
    let kept = malformed.last_report.take().expect("the search's report");
    assert_eq!(kept.kind, a206_core::ErrorKind::Protocol);

    // Another extension granted `web`, or a package installed under the
    // bundled id, never reaches the searcher.
    let mut other = host_calls(&store, None, &[Capability::Web]);
    grant(&store, &other.extension.clone(), &[Capability::Web]);
    other.searcher = Some(Arc::clone(&searcher) as Arc<dyn crate::search_tool::WebSearcher>);
    let mut installed = web();
    installed.source = PluginSource::Installed {
        digest: "0".repeat(64),
    };
    let seen = searcher.seen.lock().unwrap().len();
    for mut calls in [other, installed] {
        assert_eq!(
            code(calls.handle(search(None)).await),
            Some(HostErrorCode::Denied)
        );
    }
    assert_eq!(searcher.seen.lock().unwrap().len(), seen);

    // Without the grant, or without a searcher, nothing is searched.
    let mut ungranted = calls_for(WEB_EXTENSION, &store, None, &[]);
    ungranted.searcher = Some(Arc::clone(&searcher) as Arc<dyn crate::search_tool::WebSearcher>);
    assert_eq!(
        code(ungranted.handle(search(None)).await),
        Some(HostErrorCode::Denied)
    );
    let mut unwired = web();
    unwired.searcher = None;
    assert_eq!(
        code(unwired.handle(search(None)).await),
        Some(HostErrorCode::Unsupported)
    );
    assert_eq!(searcher.seen.lock().unwrap().len(), seen);
}

#[tokio::test]
async fn downloads_stream_to_the_workspace_whole_or_not_at_all() {
    let (dir, store) = store();
    let workspace = dir.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let site = host();
    let mut net = FakeNet::default();
    net.dns.insert(site.clone(), vec![public()]);
    let url = |path: &str| format!("https://{site}/{path}");
    let body: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    net.routes.insert(
        url("data.bin"),
        (
            200,
            vec![("content-type", "application/octet-stream".into())],
            body.clone(),
        ),
    );
    net.routes.insert(
        url("huge"),
        (
            200,
            vec![],
            vec![0; crate::extension_host::download::MAX_DOWNLOAD as usize + 1],
        ),
    );
    let net = Arc::new(net);
    let both = [Capability::Web, Capability::WriteWorkspace];
    let web = |granted: &[Capability]| {
        let mut calls = calls_for(WEB_EXTENSION, &store, Some(workspace.clone()), granted);
        grant(&store, WEB_EXTENSION, granted);
        calls.net = Arc::clone(&net) as Arc<dyn Net>;
        calls
    };
    let download = |from: &str, to: &str, overwrite: bool| HostRequest::WebDownload {
        url: url(from),
        path: to.into(),
        overwrite,
    };
    let leftovers = || {
        std::fs::read_dir(&workspace)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.ends_with(".tmp"))
            .count()
    };

    let HostReply::Downloaded(saved) = web(&both)
        .handle(download("data.bin", "data.bin", false))
        .await
    else {
        panic!("a public file is saved under web and write_workspace");
    };
    assert_eq!(std::fs::read(workspace.join("data.bin")).unwrap(), body);
    assert_eq!(saved.bytes, body.len() as u64);
    assert_eq!(saved.status, 200);
    assert_eq!(
        saved.content_type.as_deref(),
        Some("application/octet-stream")
    );
    assert_eq!(
        saved.sha256,
        crate::instructions::hex(&sha2::Sha256::digest(&body))
    );

    // An existing file is refused before any request, unless overwritten.
    let requested = net.seen.lock().unwrap().len();
    assert_eq!(
        code(
            web(&both)
                .handle(download("data.bin", "data.bin", false))
                .await
        ),
        Some(HostErrorCode::Exists)
    );
    assert_eq!(net.seen.lock().unwrap().len(), requested);
    std::fs::write(workspace.join("data.bin"), b"old").unwrap();
    assert!(matches!(
        web(&both)
            .handle(download("data.bin", "data.bin", true))
            .await,
        HostReply::Downloaded(_)
    ));
    assert_eq!(std::fs::read(workspace.join("data.bin")).unwrap(), body);

    // A failed status or a body over the bound writes nothing.
    assert_eq!(
        code(
            web(&both)
                .handle(download("missing", "missing", false))
                .await
        ),
        Some(HostErrorCode::NotFound)
    );
    assert_eq!(
        code(web(&both).handle(download("huge", "huge", false)).await),
        Some(HostErrorCode::TooLarge)
    );
    assert!(!workspace.join("missing").exists());
    assert!(!workspace.join("huge").exists());
    assert_eq!(leftovers(), 0);

    // A path outside the workspace is refused, and so is either grant alone.
    assert_eq!(
        code(
            web(&both)
                .handle(download("data.bin", "../out", false))
                .await
        ),
        Some(HostErrorCode::Invalid)
    );
    for granted in [&[Capability::Web][..], &[Capability::WriteWorkspace]] {
        assert_eq!(
            code(
                web(granted)
                    .handle(download("data.bin", "other", false))
                    .await
            ),
            Some(HostErrorCode::Denied)
        );
    }
    assert!(!workspace.join("other").exists());
}

#[tokio::test]
async fn downloads_take_absolute_paths_in_the_project_or_a_writable_granted_folder() {
    let (dir, store) = store();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let project = base.join("project");
    let (writable, readable) = (base.join("writable"), base.join("readable"));
    for folder in [&project, &writable, &readable] {
        std::fs::create_dir_all(folder).unwrap();
    }
    let site = host();
    let mut net = FakeNet::default();
    net.dns.insert(site.clone(), vec![public()]);
    let url = |path: &str| format!("https://{site}/{path}");
    net.routes
        .insert(url("file"), (200, vec![], b"whole".to_vec()));
    net.routes.insert(
        url("part"),
        (
            206,
            vec![("content-range", "bytes 0-3/100".into())],
            b"part".to_vec(),
        ),
    );
    let net = Arc::new(net);
    let thread = a206_core::Thread::new("t".into(), a206_core::Mode::Chat);
    let id = thread.id;
    {
        let mut held = store.lock().unwrap();
        held.state.threads.push(thread);
        for (folder, write) in [(&writable, true), (&readable, false)] {
            held.state
                .settings
                .folder_grants
                .push(crate::folders::for_conversation(
                    id,
                    folder.clone(),
                    write,
                    None,
                    None,
                    0,
                ));
        }
    }
    let both = [Capability::Web, Capability::WriteWorkspace];
    let web = |workspace: Option<PathBuf>, effective: &[Capability]| {
        let mut calls = calls_for(WEB_EXTENSION, &store, workspace, effective);
        grant(&store, WEB_EXTENSION, &both);
        calls.declared = both.into();
        calls.folders = Some(id);
        calls.net = Arc::clone(&net) as Arc<dyn Net>;
        calls
    };
    let download = |from: &str, to: &std::path::Path, overwrite: bool| HostRequest::WebDownload {
        url: url(from),
        path: to.display().to_string(),
        overwrite,
    };

    // An absolute path inside the project is the project's file.
    let saved = web(Some(project.clone()), &both)
        .handle(download("file", &project.join("a.bin"), false))
        .await;
    assert!(matches!(saved, HostReply::Downloaded(_)), "{saved:?}");
    assert_eq!(std::fs::read(project.join("a.bin")).unwrap(), b"whole");

    // Without a project, a writable granted folder stands in for writing;
    // Web still comes from the conversation.
    let saved = web(None, &[Capability::Web])
        .handle(download("file", &writable.join("b.bin"), false))
        .await;
    assert!(matches!(saved, HostReply::Downloaded(_)), "{saved:?}");
    assert_eq!(std::fs::read(writable.join("b.bin")).unwrap(), b"whole");
    assert_ne!(
        web(None, &[Capability::Web])
            .handle(download("file", &readable.join("c.bin"), false))
            .await,
        HostReply::Done
    );
    assert!(!readable.join("c.bin").exists());
    assert_eq!(
        code(
            web(None, &[])
                .handle(download("file", &writable.join("d.bin"), false))
                .await
        ),
        Some(HostErrorCode::Denied),
        "a folder never gives Web"
    );
    assert!(!writable.join("d.bin").exists());

    // Part of a file is never saved as the file, even over an old one.
    std::fs::write(project.join("old.bin"), b"old").unwrap();
    assert_eq!(
        code(
            web(Some(project.clone()), &both)
                .handle(download("part", &project.join("old.bin"), true))
                .await
        ),
        Some(HostErrorCode::Network)
    );
    assert_eq!(std::fs::read(project.join("old.bin")).unwrap(), b"old");

    // A grant withdrawn during the transfer stops the publish.
    let refused = crate::extension_host::download::download(
        net.as_ref(),
        crate::extension_host::workspace::Root::from(project.clone()),
        &url("file"),
        "withdrawn.bin".into(),
        false,
        tokio::time::Instant::now() + TIMEOUT,
        Box::new(|| false),
    )
    .await;
    assert_eq!(refused.err().map(|f| f.code), Some(HostErrorCode::Denied));
    assert!(!project.join("withdrawn.bin").exists());
}
