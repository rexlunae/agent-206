//! Every page's text is readable in light and dark: each route is rendered with
//! a loaded snapshot, styled with the real stylesheets, and measured in a
//! headless Chrome by fc-dioxus's readable-text check (WCAG AA contrast against
//! what is actually painted behind each text node).
//!
//! Chrome is required. The test fails, rather than skips, when it finds none:
//! set `CHROME_PATH` to a Chrome or Chromium binary.

use crate::route::Route;
use crate::{Preloaded, empty_snapshot};
use a206_core::{CodingBackend, Message, Mode, Project, Role, RunState, Snapshot, Thread};
use dioxus::history::{History, MemoryHistory};
use fc_dioxus::prelude::*;
use fc_dioxus::testing::READABLE_TEXT_SCRIPT;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// A workspace with a project, conversations and messages, so pages render
/// their populated states and not only their empty ones.
fn snapshot() -> (Snapshot, Uuid) {
    let mut snapshot = empty_snapshot();
    // A workspace already set up, so setup does not open over every page;
    // `/welcome` opens it on purpose.
    snapshot.settings.providers.push(a206_core::ProviderConfig {
        id: Uuid::new_v4(),
        label: "Readable provider".to_string(),
        base_url: "http://127.0.0.1:11434".to_string(),
        credential: None,
        api: Default::default(),
        shared: false,
    });
    let project = Project {
        id: Uuid::new_v4(),
        name: "Readable project".to_string(),
        root: "/tmp/readable".to_string(),
        manager: Uuid::new_v4(),
    };
    let mut chat = Thread::new("Readable conversation".to_string(), Mode::Chat);
    chat.project = Some(project.id);
    chat.messages = vec![
        Message::new(
            Role::User,
            "Summarise the open pull requests.".to_string(),
            1,
            CodingBackend::default(),
        ),
        Message::new(
            Role::Assistant,
            // Every Markdown construct a reply renders, so each is measured.
            "## Open pull requests\n\nThree are open; **one** is *waiting* on ~~CI~~ review, \
             see [the list](https://example.invalid/pulls) and `cargo test`.\n\n\
             > Merging needs a review.\n\n\
             - [x] Tests pass\n- [ ] Review\n\n\
             1. First\n2. Second\n\n\
             | PR | Lines |\n|---|--:|\n| Fix | 12 |\n\n\
             ```rust\nfn main() { let answer = 42; // done\n}\n```\n\n\
             ```unknownlang\nplain\n```\n\n---\n\nDone."
                .to_string(),
            2,
            CodingBackend::default(),
        ),
    ];
    // Tools with their own views: a search's sources and a file edit's diff.
    chat.messages[1].tool_calls = [
        (
            crate::tools::WEB_SEARCH,
            serde_json::json!({"query": "open pull requests"}),
            Some(
                serde_json::json!({"service": "Search", "query": "open pull requests", "results": [
                    {"title": "Pull requests", "url": "https://example.invalid/pulls"},
                    {"url": "https://www.example.invalid/review"},
                ]})
                .to_string(),
            ),
        ),
        (
            crate::tools::EDIT_FILE,
            serde_json::json!({"path": "src/main.rs", "old_text": "fn main() {\n    run();\n}\n", "new_text": "fn main() {\n    run().unwrap();\n}\n"}),
            Some("edited src/main.rs".to_string()),
        ),
    ]
    .into_iter()
    .map(|(tool, arguments, output)| {
        let mut call: a206_core::ToolCall = serde_json::from_value(serde_json::json!({
            "id": Uuid::new_v4().to_string(),
            "tool": tool,
            "arguments": arguments.to_string(),
            "digest": Uuid::new_v4().to_string(),
            "state": "succeeded",
        }))
        .unwrap();
        call.output = output;
        call
    })
    .collect();
    // Usage the details list, beside figures no provider reported.
    let last = a206_core::Usage {
        input_tokens: Some(18_420),
        output_tokens: Some(612),
        cost: None,
    };
    chat.usage = Some(last.clone());
    chat.run_usage = Some(last);
    chat.usage_total.reports = 3;
    chat.usage_total.input_tokens.sum = 41_250;
    chat.usage_total.output_tokens.sum = 1_930;
    let mut child = Thread::new("Delegated check".to_string(), Mode::Chat);
    child.parent = Some(chat.id);
    // The helper's card in the conversation that started it (GW-027): a
    // report and recent messages to show when it is expanded.
    child.state = RunState::Running;
    child.report = Some(Box::new(a206_core::HelperReport {
        status: "Reading the CI logs of the three open pull requests".to_string(),
        detail: Some("Two pass; the third times out in the browser suite.".to_string()),
        progress: Some(60),
        at: 1,
        number: 2,
    }));
    child.messages = vec![
        Message::new(
            Role::User,
            "Check CI on the open pull requests and say which need a rerun.".to_string(),
            1,
            CodingBackend::default(),
        ),
        Message::new(
            Role::Assistant,
            "Starting with the newest pull request.".to_string(),
            2,
            CodingBackend::default(),
        ),
    ];
    let mut spawn: a206_core::ToolCall = serde_json::from_value(serde_json::json!({
        "id": Uuid::new_v4().to_string(),
        "tool": crate::tools::HELPER_SPAWN,
        "arguments": serde_json::json!({"title": child.title, "task": "Check CI"}).to_string(),
        "digest": Uuid::new_v4().to_string(),
        "state": "succeeded",
    }))
    .unwrap();
    spawn.output = Some(serde_json::json!({"thread": child.id, "state": "running"}).to_string());
    chat.messages[1].tool_calls.push(spawn);
    let id = chat.id;
    snapshot.projects = vec![project];
    // One conversation in each other state, so every state's badge in the
    // conversation list is checked too.
    let mut others: Vec<Thread> = [
        ("Release notes draft", RunState::Complete),
        ("Stopped refactor", RunState::Cancelled),
        (
            "Failed import with a title long enough to be cut at the end of its line",
            RunState::Failed,
        ),
        ("Running tests", RunState::Running),
        ("Which branch?", RunState::Running),
    ]
    .into_iter()
    .map(|(title, state)| {
        let mut thread = Thread::new(title.to_string(), Mode::Chat);
        thread.state = state;
        thread
    })
    .collect();
    if let Some(asking) = others.last_mut() {
        asking.prompts = vec![a206_core::UserPrompt {
            id: Uuid::new_v4(),
            call: Uuid::new_v4().to_string(),
            question: "Which branch?".to_string(),
            choices: vec![],
            other: true,
            requested_at: 1,
        }];
    }
    snapshot.threads = vec![chat, child];
    snapshot.threads.extend(others);
    // Bundled and installed extensions plus a prepared proposal so /extensions
    // renders its populated cards, switches, disclosures and audit states.
    snapshot.plugins = vec![
        a206_core::PluginSummary {
            id: "agent206.workspace".to_string(),
            name: "Workspace files".to_string(),
            description: "Lists, finds, searches, reads and edits files in a project workspace, and shows an overview panel.".to_string(),
            capabilities: std::collections::BTreeSet::from([
                a206_core::Capability::ReadWorkspace,
                a206_core::Capability::WriteWorkspace,
            ]),
            enabled: true,
            version: "0.7.0".to_string(),
            granted: std::collections::BTreeSet::from([a206_core::Capability::ReadWorkspace]),
            tools: vec![a206_core::extension::ToolSpec {
                name: "list_directory".to_string(),
                description: "List the entries of a directory in the project workspace.".to_string(),
                capabilities: std::collections::BTreeSet::from([
                    a206_core::Capability::ReadWorkspace,
                ]),
                params: vec![],
                side_effects: false,
                whole_output: false,
            }],
            panels: vec![a206_core::extension::PanelSpec {
                id: "overview".to_string(),
                title: "Workspace overview".to_string(),
                capabilities: std::collections::BTreeSet::from([
                    a206_core::Capability::ReadWorkspace,
                ]),
            }],
            triggers: vec![a206_core::extension::TriggerSpec {
                name: "file_changed".to_string(),
                description: "Fires when a watched workspace file changes.".to_string(),
                capabilities: std::collections::BTreeSet::from([
                    a206_core::Capability::ReadWorkspace,
                ]),
                params: vec![],
                side_effects: false,
                whole_output: false,
            }],
            hooks: vec![],
            hosts: vec![],
            source: a206_core::PluginSource::Bundled,
        },
        a206_core::PluginSummary {
            id: "community.feeds".to_string(),
            name: "Feed watcher".to_string(),
            description: "Checks public RSS and Atom feeds over HTTPS.".to_string(),
            capabilities: std::collections::BTreeSet::from([a206_core::Capability::Network]),
            enabled: false,
            version: "1.2.0".to_string(),
            granted: std::collections::BTreeSet::new(),
            tools: vec![a206_core::extension::ToolSpec {
                name: "fetch_feed".to_string(),
                description: "Read entries from an allowed feed URL.".to_string(),
                capabilities: std::collections::BTreeSet::from([a206_core::Capability::Network]),
                params: vec![],
                side_effects: false,
                whole_output: false,
            }],
            panels: vec![],
            triggers: vec![],
            hooks: vec![],
            hosts: vec!["feeds.example.invalid".to_string()],
            source: a206_core::PluginSource::Installed {
                digest: format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()),
            },
        },
    ];
    snapshot.extension_proposals = vec![a206_core::ExtensionProposal {
        digest: format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()),
        thread: id,
        proposed_at: 1,
        summary: a206_core::PluginSummary {
            id: "community.summary".to_string(),
            name: "Release helper".to_string(),
            description: "Summarises release notes for review.".to_string(),
            capabilities: std::collections::BTreeSet::from([a206_core::Capability::ReadWorkspace]),
            enabled: false,
            version: "0.1.0".to_string(),
            granted: std::collections::BTreeSet::new(),
            tools: vec![],
            panels: vec![],
            triggers: vec![],
            hooks: vec![],
            hosts: vec![],
            source: a206_core::PluginSource::Bundled,
        },
    }];
    // An agent staffed on the project, so its page shows a populated queue.
    if let Some(project) = snapshot.projects.first().map(|project| project.id) {
        snapshot.staffing.push(a206_core::Staffing {
            agent: "rae".to_string(),
            project,
            capabilities: a206_core::Function::Code.ceiling(),
            tool_permissions: Default::default(),
            budget: a206_core::ToolBudget::default(),
            daily_tokens: None,
            default: true,
        });
    }
    (snapshot, id)
}

#[derive(Clone)]
struct Page {
    snapshot: Snapshot,
    theme: Theme,
    design: Design,
}

#[component]
fn Root() -> Element {
    let page = use_context::<Page>();
    // As in `App`: the shell reads the appearance dialog's open state.
    crate::overlays::use_navigation();
    let choice = use_signal(|| ThemeChoice::from_design(page.design));
    use_context_provider(|| choice);
    rsx! {
        style { {include_str!("../assets/app.css")} }
        FutureCss { theme: page.theme, design: choice().design, palette: choice().palette,
            stylesheets: Stylesheets::Inline,
            Router::<Route> {}
        }
    }
}

/// How much of a conversation's details or shell modal overlays a page shows.
#[derive(Clone, Copy, PartialEq)]
enum Details {
    Closed,
    /// The conversation details dialog, with its sections as they start.
    Dialog,
    /// The conversation details dialog with every section open.
    Sections,
    /// The Mode prompts modal dialog open over the page.
    ModePrompts,
}

/// The page at `path`, showing as much of a conversation's `details`.
fn render(path: &str, page: Page, details: Details) -> String {
    crate::route::tests::configured();
    let mut dom = VirtualDom::new(Root);
    dom.provide_root_context(Rc::new(MemoryHistory::with_initial_path(path)) as Rc<dyn History>);
    dom.provide_root_context(Preloaded(page.snapshot.clone()));
    // Pages that ask the gateway, such as an agent's, get its agents and queue.
    let project = page.snapshot.projects.first().map(|project| project.id);
    let agents = crate::agents::tests::answers(project.unwrap_or_default());
    let thread = page
        .snapshot
        .threads
        .first()
        .map(|t| t.id)
        .unwrap_or_default();
    let answers = crate::state::Answers(Rc::new(move |command: &a206_core::Command| {
        agents(command).or_else(|| crate::graphs::tests::answer(command, thread))
    }));
    dom.provide_root_context(answers.clone());
    dom.provide_root_context(page);
    dom.rebuild_in_place();
    // An old task address opens its dialog and moves to the page under it;
    // a dialog then learns it opens in place here.
    for _ in 0..4 {
        dom.render_immediate(&mut dioxus::core::NoOpMutations);
    }
    let asks_gateway = ["/agents", "/work", "/schedules", "/graphs"]
        .iter()
        .any(|page| path.starts_with(page));
    if asks_gateway {
        // Let the page's reads come back and render what they bring.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a test runtime");
        let settle = |dom: &mut VirtualDom| {
            for _ in 0..4 {
                runtime.block_on(async {
                    let _quiet = tokio::time::timeout(
                        std::time::Duration::from_millis(50),
                        dom.wait_for_work(),
                    )
                    .await;
                });
                dom.render_immediate(&mut dioxus::core::NoOpMutations);
            }
        };
        settle(&mut dom);
        // The board's active ticket opens in its dialog, so its trail is
        // measured too.
        if path.starts_with("/work")
            && details != Details::Closed
            && let Some(project) = project
            && let Some(a206_core::Reply::Tickets(listed)) =
                (answers.0)(&a206_core::Command::Tickets {
                    query: a206_core::tickets::TicketQuery {
                        project,
                        ..Default::default()
                    },
                })
            && let Some(active) = listed
                .tickets
                .iter()
                .find(|ticket| ticket.status == a206_core::tickets::TicketStatus::Active)
            && let Some(crate::tickets::Opened(mut open)) =
                crate::state::provided::<crate::tickets::Opened>(&dom)
        {
            let id = active.id;
            dom.in_scope(ScopeId::ROOT, || open.set(Some(id)));
            settle(&mut dom);
            let html = dioxus_ssr::render(&dom);
            assert!(
                html.contains("Who has held"),
                "the ticket's trail did not show at {path}"
            );
        }
        let html = dioxus_ssr::render(&dom);
        assert!(
            path != "/agents/rae" || html.contains("Tag the release"),
            "the agent page at {path} did not show its queue"
        );
    }
    if details == Details::ModePrompts
        && let Some(overlays) = crate::state::provided::<crate::overlays::Overlays>(&dom)
    {
        dom.in_scope(ScopeId::ROOT, || overlays.open_mode_prompts());
        for _ in 0..3 {
            dom.render_immediate(&mut dioxus::core::NoOpMutations);
        }
        let html = dioxus_ssr::render(&dom);
        assert!(
            html.contains("Mode prompts</h2>") && html.contains("Save prompt"),
            "Mode prompts dialog did not open on {path}"
        );
    } else if details != Details::Closed
        && let Some(shared) = crate::state::provided::<crate::conversation::Details>(&dom)
    {
        // The details are those of the conversation the address names.
        let conversation = path
            .rsplit('/')
            .next()
            .and_then(|last| last.split('?').next())
            .and_then(|id| uuid::Uuid::parse_str(id).ok());
        dom.in_scope(ScopeId::ROOT, || {
            let crate::conversation::Details {
                mut open,
                mut expanded,
            } = shared;
            open.set(conversation);
            expanded.set(details == Details::Sections);
        });
        // Twice: a dialog finds out that nothing here can show it as a modal
        // one, and then opens in place, where its text can be measured.
        for _ in 0..3 {
            dom.render_immediate(&mut dioxus::core::NoOpMutations);
        }
        // Only a conversation's page has details to open.
        let html = dioxus_ssr::render(&dom);
        assert!(
            conversation.is_none()
                || html.contains("Conversation details</h2>") && html.contains(" open=true"),
            "the details of {path} did not open"
        );
    }
    dioxus_ssr::render(&dom)
}

/// The theme attributes FutureCss puts on its root, which the running app
/// copies to `<html>` so the page canvas follows the scheme too.
fn root_theme_attributes(body: &str) -> &str {
    let at = body.find("data-fc-version").unwrap_or(0);
    let start = body[..at]
        .rfind("<div")
        .map_or(at, |open| open + "<div".len());
    let end = body[at..].find('>').map_or(at, |close| at + close);
    &body[start..end]
}

fn document(body: &str) -> String {
    let theme = root_theme_attributes(body);
    format!(
        "<!DOCTYPE html><html lang=\"en\" {theme}><head><meta charset=\"utf-8\"></head><body>{body}\
         <script>{READABLE_TEXT_SCRIPT}</script>\
         <script>addEventListener('load', () => {{\
         for (const d of document.querySelectorAll('dialog[open]')) {{ d.close(); d.showModal(); }}\
         for (const a of document.getAnimations()) if (a.effect?.getComputedTiming().endTime !== Infinity) a.finish();\
         const out = document.createElement('pre'); out.id = 'readable-result'; \
         out.textContent = JSON.stringify(window.fcReadableText(document.body)); \
         out.hidden = true; document.body.append(out);}});</script></body></html>"
    )
}

pub(crate) fn chrome() -> PathBuf {
    let candidates = std::env::var_os("CHROME_PATH")
        .map(PathBuf::from)
        .into_iter()
        .chain(
            [
                "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
                "/Applications/Chromium.app/Contents/MacOS/Chromium",
                "/usr/bin/google-chrome",
                "/usr/bin/chromium",
                "/usr/bin/chromium-browser",
                "/opt/pw-browsers/chromium/chrome-linux64/chrome",
            ]
            .into_iter()
            .map(PathBuf::from),
        );
    let mut tried = Vec::new();
    for candidate in candidates {
        if candidate.is_file() {
            return candidate;
        }
        tried.push(candidate);
    }
    panic!("no Chrome found for the readable-text check; set CHROME_PATH. Tried {tried:?}");
}

/// Far longer than Chrome needs for one page, even on a busy runner.
const CHROME_LIMIT: Duration = Duration::from_secs(60);

/// Whether `command` ended by itself within `limit`. One that did not is
/// stopped.
fn ends_within(command: &mut Command, limit: Duration) -> bool {
    let mut child = command.spawn().unwrap();
    let started = Instant::now();
    loop {
        if child.try_wait().unwrap().is_some() {
            return true;
        }
        if started.elapsed() >= limit {
            child.kill().unwrap();
            child.wait().unwrap();
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// What Chrome printed for `file`: the document it ended up with, and its log.
/// Headless Chrome now and then never exits, so one that overruns is started
/// once more, with a profile of its own.
fn dump(chrome: &Path, file: &Path, dir: &Path, name: &str) -> (String, String) {
    // Files, not pipes: a helper process that outlives Chrome would hold a
    // pipe open.
    let [page, log] = ["dom", "log"].map(|kind| dir.join(format!("{name}.{kind}")));
    let ended = ["profile", "profile-again"].iter().any(|profile| {
        ends_within(
            Command::new(chrome)
                .args([
                    "--headless=new",
                    "--no-sandbox",
                    "--disable-gpu",
                    "--no-first-run",
                    "--window-size=1280,900",
                    "--virtual-time-budget=2000",
                    // Measure settled pages, not the opening frames of the entrance animation.
                    "--force-prefers-reduced-motion",
                ])
                .arg(format!("--user-data-dir={}", dir.join(profile).display()))
                .arg("--dump-dom")
                .arg(format!("file://{}", file.display()))
                .stdin(Stdio::null())
                .stdout(File::create(&page).unwrap())
                .stderr(File::create(&log).unwrap()),
            CHROME_LIMIT,
        )
    });
    let [page, log] =
        [page, log].map(|path| String::from_utf8_lossy(&std::fs::read(path).unwrap()).into_owned());
    assert!(
        ended,
        "{name}: Chrome did not finish within {CHROME_LIMIT:?}, twice\n{log}"
    );
    (page, log)
}

/// The JSON a page's script left in the element with `id`, read from the
/// document Chrome ends up with.
pub(crate) fn result(
    chrome: &Path,
    file: &Path,
    dir: &Path,
    id: &str,
    name: &str,
) -> serde_json::Value {
    let (dom, log) = dump(chrome, file, dir, name);
    let start = dom
        .find(&format!("id=\"{id}\""))
        .and_then(|at| dom[at..].find('>').map(|close| at + close + 1));
    let Some(start) = start else {
        panic!("{name}: the check did not run\n{log}");
    };
    let end = dom[start..]
        .find("</pre>")
        .map_or(dom.len(), |close| start + close);
    let text = dom[start..end]
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{name}: {error}: {text}"))
}

fn measure(chrome: &Path, html: &str, dir: &Path, name: &str) -> serde_json::Value {
    let file = dir.join(format!("{name}.html"));
    std::fs::write(&file, html).unwrap();
    result(chrome, &file, dir, "readable-result", name)
}

/// What a page shows in a window `width` wide: whether it scrolls sideways,
/// and where its title, its body and the first control in the body are. The
/// page is loaded in a frame of that size, so the styles see a window that
/// narrow, and reports to the document around it.
fn narrow(
    chrome: &Path,
    body: &str,
    dir: &Path,
    name: &str,
    (width, height): (u32, u32),
) -> serde_json::Value {
    const MEASURE: &str = r#"addEventListener('load', () => {
        for (const d of document.querySelectorAll('dialog[open]')) { d.close(); d.showModal(); }
        // A spinner loops forever, and finishing one throws.
        for (const a of document.getAnimations()) if (a.effect?.getComputedTiming().endTime !== Infinity) a.finish();
        const box = e => { const b = e.getBoundingClientRect(); return { left: b.left, right: b.right, top: b.top, bottom: b.bottom, width: b.width, height: b.height }; };
        const title = document.querySelector('h1');
        const page = title && document.querySelector('[aria-labelledby="' + title.id + '"]');
        const header = page && page.querySelector('header');
        const body = header && header.nextElementSibling;
        const control = body && body.querySelector('button, select, input, textarea, a[href]');
        const dialog = document.querySelector('dialog[open]');
        const dialogBody = dialog && dialog.querySelector('.fc-dialog__body');
        parent.postMessage(JSON.stringify({
            window: { width: innerWidth, height: innerHeight },
            scroll: document.documentElement.scrollWidth,
            scrollHeight: document.documentElement.scrollHeight,
            title: title && box(title), body: body && box(body), control: control && box(control),
            dialog: dialog && Object.assign(box(dialog), {
                scrollWidth: dialog.scrollWidth,
                clientWidth: dialog.clientWidth,
                bodyScrollWidth: dialogBody ? dialogBody.scrollWidth : 0,
                bodyClientWidth: dialogBody ? dialogBody.clientWidth : 0,
            }),
        }), '*');
    });"#;
    let theme = root_theme_attributes(body);
    let page = dir.join(format!("{name}.html"));
    std::fs::write(
        &page,
        format!(
            "<!DOCTYPE html><html lang=\"en\" {theme}><head><meta charset=\"utf-8\"></head>\
             <body style=\"margin:0\">{body}<script>{MEASURE}</script></body></html>"
        ),
    )
    .unwrap();
    let outer = dir.join(format!("{name}-window.html"));
    std::fs::write(
        &outer,
        format!(
            "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"></head><body>\
             <script>addEventListener('message', event => {{ const out = document.createElement('pre'); \
             out.id = 'narrow-result'; out.hidden = true; out.textContent = event.data; document.body.append(out); }});</script>\
             <iframe src=\"{name}.html\" width=\"{width}\" height=\"{height}\" style=\"border:0\"></iframe></body></html>"
        ),
    )
    .unwrap();
    result(chrome, &outer, dir, "narrow-result", name)
}

/// Every page that needs no conversation id.
fn page_paths() -> Vec<String> {
    [
        "/",
        "/conversations",
        "/projects",
        "/work",
        "/activity",
        "/running",
        "/waiting",
        "/connections",
        "/messengers",
        "/models",
        "/downloads",
        "/extensions",
        "/documents",
        "/memory",
        "/schedules",
        "/graphs",
        "/settings/appearance",
        "/agents",
        "/agents/rae",
        "/settings",
        "/settings/tools",
        "/settings/security",
        "/settings/import",
        "/joshua",
        "/gateway",
        "/welcome",
        "/no-such-page",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

#[test]
fn every_page_is_readable_in_light_and_dark() {
    let chrome = chrome();
    let dir = std::env::temp_dir().join(format!("a206-readable-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let (snapshot, chat) = snapshot();
    let mut paths = page_paths();
    paths.push(format!("/conversations/{chat}"));
    // A conversation with no messages yet shows its welcome and commands.
    paths.push(format!("/conversations/{}", snapshot.threads[1].id));
    let mut failures = Vec::new();
    for path in &paths {
        for (scheme, theme) in [("light", Theme::Light), ("dark", Theme::Dark)] {
            let body = render(
                path,
                Page {
                    snapshot: snapshot.clone(),
                    theme,
                    design: Design::Helix,
                },
                // Measured open, so the text of every section is checked.
                Details::Sections,
            );
            let name = format!("{}-{scheme}", path.trim_matches('/').replace('/', "-"));
            let result = measure(&chrome, &document(&body), &dir, &name);
            let checked = result["checked"].as_u64().unwrap_or(0);
            assert!(checked > 0, "{path} ({scheme}) measured no text");
            for failure in result["failures"].as_array().into_iter().flatten() {
                failures.push(format!("{path} ({scheme}): {failure}"));
            }
        }
    }
    // Mode prompts opens as a modal dialog over the current page (no dedicated URL).
    for (scheme, theme) in [("light", Theme::Light), ("dark", Theme::Dark)] {
        let body = render(
            "/",
            Page {
                snapshot: snapshot.clone(),
                theme,
                design: Design::Helix,
            },
            Details::ModePrompts,
        );
        let name = format!("mode-prompts-{scheme}");
        let result = measure(&chrome, &document(&body), &dir, &name);
        let checked = result["checked"].as_u64().unwrap_or(0);
        assert!(checked > 0, "mode-prompts ({scheme}) measured no text");
        for failure in result["failures"].as_array().into_iter().flatten() {
            failures.push(format!("mode-prompts ({scheme}): {failure}"));
        }
    }
    // Leave the pages behind on failure so they can be opened and inspected.
    if failures.is_empty() {
        std::fs::remove_dir_all(&dir).ok();
    }
    assert!(
        failures.is_empty(),
        "unreadable text (pages in {}):\n{}",
        dir.display(),
        failures.join("\n")
    );
}

/// Every design and its palette keeps the main pages readable: the workspace,
/// a conversation with every Markdown construct and tool view, and the setup
/// checklist on its feature card.
#[test]
fn every_design_is_readable_in_light_and_dark() {
    let chrome = chrome();
    let dir = std::env::temp_dir().join(format!("a206-designs-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let (snapshot, chat) = snapshot();
    let paths = [
        "/".to_string(),
        format!("/conversations/{chat}"),
        "/welcome".to_string(),
    ];
    let mut failures = Vec::new();
    for design in Design::ALL {
        for path in &paths {
            for (scheme, theme) in [("light", Theme::Light), ("dark", Theme::Dark)] {
                let body = render(
                    path,
                    Page {
                        snapshot: snapshot.clone(),
                        theme,
                        design: *design,
                    },
                    Details::Sections,
                );
                let name = format!(
                    "{}-{}-{scheme}",
                    design.as_str(),
                    path.trim_matches('/').replace('/', "-")
                );
                let result = measure(&chrome, &document(&body), &dir, &name);
                let checked = result["checked"].as_u64().unwrap_or(0);
                assert!(
                    checked > 0,
                    "{path} ({}, {scheme}) measured no text",
                    design.as_str()
                );
                for failure in result["failures"].as_array().into_iter().flatten() {
                    failures.push(format!("{path} ({}, {scheme}): {failure}", design.as_str()));
                }
            }
        }
    }
    if failures.is_empty() {
        std::fs::remove_dir_all(&dir).ok();
    }
    assert!(
        failures.is_empty(),
        "unreadable text (pages in {}):\n{}",
        dir.display(),
        failures.join("\n")
    );
}

/// Gateway setup takes the place of every page until a gateway is chosen, so
/// it stays readable in every design too. With `A206_CAPTURE_DIR` set, each
/// rendering is also written there for review.
#[test]
fn gateway_setup_is_readable_in_every_design() {
    let chrome = chrome();
    let dir = std::env::temp_dir().join(format!("a206-setup-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let capture = std::env::var_os("A206_CAPTURE_DIR").map(PathBuf::from);
    let mut failures = Vec::new();
    for design in Design::ALL {
        for (scheme, theme) in [("light", Theme::Light), ("dark", Theme::Dark)] {
            crate::route::tests::configured();
            let mut dom = VirtualDom::new(Root);
            dom.provide_root_context(
                Rc::new(MemoryHistory::with_initial_path("/")) as Rc<dyn History>
            );
            dom.provide_root_context(Preloaded(empty_snapshot()));
            dom.provide_root_context(Page {
                snapshot: empty_snapshot(),
                theme,
                design: *design,
            });
            dom.rebuild_in_place();
            let state =
                crate::state::provided::<crate::State>(&dom).expect("the shell provides its state");
            dom.in_scope(ScopeId::ROOT, || {
                let mut setup = state.setup;
                setup.set(true);
            });
            // Let setup learn how this client is configured, then show it.
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let _settled = tokio::time::timeout(
                        std::time::Duration::from_secs(5),
                        dom.wait_for_work(),
                    )
                    .await;
                });
            for _ in 0..3 {
                dom.render_immediate(&mut dioxus::core::NoOpMutations);
            }
            let body = dioxus_ssr::render(&dom);
            assert!(
                body.contains("Gateway setup steps"),
                "setup did not show: {body}"
            );
            let name = format!("setup-{}-{scheme}", design.as_str());
            let page = document(&body);
            if let Some(capture) = &capture {
                std::fs::create_dir_all(capture).unwrap();
                std::fs::write(capture.join(format!("{name}.html")), &page).unwrap();
            }
            let result = measure(&chrome, &page, &dir, &name);
            assert!(
                result["checked"].as_u64().unwrap_or(0) > 0,
                "{name} measured no text"
            );
            for failure in result["failures"].as_array().into_iter().flatten() {
                failures.push(format!("{name}: {failure}"));
            }
        }
    }
    if failures.is_empty() {
        std::fs::remove_dir_all(&dir).ok();
    }
    assert!(
        failures.is_empty(),
        "unreadable text (pages in {}):\n{}",
        dir.display(),
        failures.join("\n")
    );
}

#[cfg(unix)]
#[test]
fn a_command_that_never_ends_is_stopped() {
    assert!(ends_within(&mut Command::new("true"), CHROME_LIMIT));
    let hangs = &mut Command::new("sleep");
    assert!(!ends_within(hangs.arg("600"), Duration::from_millis(20)));
}

/// Writes every page, in light and dark, as a self-contained HTML file in the
/// directory named by `A206_CAPTURE_DIR`, for reviewing layout changes by eye
/// in a browser. `A206_CAPTURE_DESIGN` names a design other than Helix. Not a
/// check: run it with `cargo test -p a206-ui capture_every_page -- --ignored`.
#[test]
#[ignore = "writes pages for review; needs A206_CAPTURE_DIR"]
fn capture_every_page() {
    let out = PathBuf::from(
        std::env::var_os("A206_CAPTURE_DIR").expect("set A206_CAPTURE_DIR to a directory"),
    );
    std::fs::create_dir_all(&out).unwrap();
    let design = std::env::var("A206_CAPTURE_DESIGN")
        .ok()
        .and_then(|name| Design::ALL.iter().copied().find(|d| d.as_str() == name))
        .unwrap_or(Design::Helix);
    let (snapshot, chat) = snapshot();
    let mut paths = page_paths();
    paths.push(format!("/conversations/{chat}"));
    paths.push(format!("/conversations/{}", snapshot.threads[1].id));
    paths.push(format!(
        "/conversations/{chat}?split={}",
        snapshot.threads[1].id
    ));
    // The open conversation is captured again with its details open,
    // and once more with every section of it open.
    let open = format!("/conversations/{chat}");
    let home = "/".to_string();
    let pages = paths.iter().map(|path| (path, Details::Closed)).chain([
        (&open, Details::Dialog),
        (&open, Details::Sections),
        (&home, Details::ModePrompts),
    ]);
    for (path, details) in pages {
        for (scheme, theme) in [("light", Theme::Light), ("dark", Theme::Dark)] {
            let body = render(
                path,
                Page {
                    snapshot: snapshot.clone(),
                    theme,
                    design,
                },
                details,
            );
            let name = match path.trim_matches('/') {
                "" => "home".to_string(),
                other => other
                    .replace(&chat.to_string(), "chat")
                    .replace(&snapshot.threads[1].id.to_string(), "empty")
                    .replace(['/', '?', '='], "-"),
            };
            let name = match details {
                Details::Closed => name,
                Details::Dialog => format!("{name}-details"),
                Details::Sections => format!("{name}-details-open"),
                Details::ModePrompts => "mode-prompts".to_string(),
            };
            std::fs::write(out.join(format!("{name}-{scheme}.html")), document(&body)).unwrap();
        }
    }
}

/// A phone-width window with the sidebar open still shows each page: its
/// title, its body and a control in it keep a usable width inside the window,
/// and nothing scrolls sideways. Settings and Chat have a list of their own
/// beside the page, which lies across the top when there is no room beside.
#[test]
fn pages_stay_usable_in_a_narrow_window() {
    let chrome = chrome();
    let dir = std::env::temp_dir().join(format!("a206-narrow-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let (snapshot, chat) = snapshot();
    let cases = [
        ("/".to_string(), Details::Closed),
        ("/extensions".to_string(), Details::Closed),
        ("/settings".to_string(), Details::Closed),
        ("/connections".to_string(), Details::Closed),
        ("/messengers".to_string(), Details::Closed),
        ("/joshua".to_string(), Details::Closed),
        ("/settings/tools".to_string(), Details::Closed),
        ("/settings/security".to_string(), Details::Closed),
        ("/gateway".to_string(), Details::Closed),
        ("/".to_string(), Details::ModePrompts),
        ("/agents".to_string(), Details::Closed),
        ("/agents/rae".to_string(), Details::Closed),
        (format!("/conversations/{chat}"), Details::Closed),
    ];
    let mut failures = Vec::new();
    for (path, details) in &cases {
        let body = render(
            path,
            Page {
                snapshot: snapshot.clone(),
                theme: Theme::Light,
                design: Design::Helix,
            },
            *details,
        );
        for size in [(390, 844), (320, 700)] {
            let label = if *details == Details::ModePrompts {
                "mode-prompts".to_string()
            } else {
                path.trim_matches('/').replace('/', "-")
            };
            let name = format!("{label}-{}", size.0);
            let seen = narrow(&chrome, &body, &dir, &name, size);
            let width = seen["window"]["width"].as_f64().unwrap_or(0.0);
            let mut check = |ok: bool, what: &str| {
                if !ok {
                    failures.push(format!("{label} at {}px: {what}: {seen}", size.0));
                }
            };
            check(
                (width - f64::from(size.0)).abs() < 1.0,
                "the window is not the width asked for",
            );
            check(
                seen["scroll"]
                    .as_f64()
                    .is_some_and(|scroll| scroll <= width + 0.5),
                "the page scrolls sideways",
            );
            for (part, least) in [("title", 32.0), ("body", 150.0), ("control", 24.0)] {
                let at = |edge: &str| seen[part][edge].as_f64();
                let fits = matches!(
                    (at("left"), at("right"), at("width"), at("height")),
                    (Some(left), Some(right), Some(wide), Some(tall))
                        if left >= -0.5 && right <= width + 0.5 && wide >= least && tall > 0.0
                );
                check(
                    fits,
                    &format!("the page's {part} has no usable room in the window"),
                );
            }
            if !seen["dialog"].is_null() {
                let d = &seen["dialog"];
                let fits = matches!(
                    (
                        d["left"].as_f64(),
                        d["right"].as_f64(),
                        d["width"].as_f64(),
                        d["height"].as_f64(),
                        d["scrollWidth"].as_f64(),
                        d["clientWidth"].as_f64(),
                        d["bodyScrollWidth"].as_f64(),
                        d["bodyClientWidth"].as_f64(),
                    ),
                    (
                        Some(left),
                        Some(right),
                        Some(wide),
                        Some(tall),
                        Some(sw),
                        Some(cw),
                        Some(bsw),
                        Some(bcw),
                    ) if left >= -0.5
                        && right <= width + 0.5
                        && wide >= 200.0
                        && tall > 0.0
                        && sw <= cw + 0.5
                        && bsw <= bcw + 0.5
                );
                check(fits, "the open dialog overflows or has no usable room");
            }
        }
    }
    if failures.is_empty() {
        std::fs::remove_dir_all(&dir).ok();
    }
    assert!(
        failures.is_empty(),
        "pages unusable in a narrow window (pages in {}):\n{}",
        dir.display(),
        failures.join("\n")
    );
}

/// Desktop-native layout & dialog-fit verification at a standard desktop window
/// size (`1280x900`): ensures the app keeps a fixed viewport shell (no document
/// overflow like a scrolling webpage) and that open dialogs stay inside the
/// viewport without clipping. Set `A206_SCREENSHOT_DIR` to also write PNG
/// screenshots of every checked desktop view for visual or vision-judge review.
#[test]
fn desktop_layout_and_dialog_fit_invariants() {
    let chrome = chrome();
    let dir = std::env::temp_dir().join(format!("a206-desktop-layout-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let screenshot_dir = std::env::var_os("A206_SCREENSHOT_DIR").map(PathBuf::from);
    if let Some(ref out) = screenshot_dir {
        std::fs::create_dir_all(out).unwrap();
    }
    let (snapshot, chat) = snapshot();
    let chat_path = format!("/conversations/{chat}");
    let cases: Vec<(&str, &str, Details)> = vec![
        ("home", "/", Details::Closed),
        ("chat", &chat_path, Details::Closed),
        ("projects", "/projects", Details::Closed),
        ("agents", "/agents", Details::Closed),
        ("joshua", "/joshua", Details::Closed),
        ("settings", "/settings", Details::Closed),
        ("chat-details-dialog", &chat_path, Details::Dialog),
        ("mode-prompts-dialog", "/", Details::ModePrompts),
    ];
    let size = (1280, 900);
    let mut failures = Vec::new();
    for (label, path, details) in cases {
        let body = render(
            path,
            Page {
                snapshot: snapshot.clone(),
                theme: Theme::Dark,
                design: Design::Helix,
            },
            details,
        );
        let name = format!("desktop-{label}");
        let seen = narrow(&chrome, &body, &dir, &name, size);
        if let Some(ref out) = screenshot_dir {
            let png = out.join(format!("{name}.png"));
            let _shot = Command::new(&chrome)
                .args([
                    "--headless=new",
                    "--no-sandbox",
                    "--disable-gpu",
                    "--no-first-run",
                    "--window-size=1280,900",
                    "--virtual-time-budget=2000",
                    "--force-prefers-reduced-motion",
                ])
                .arg(format!(
                    "--user-data-dir={}",
                    dir.join("shot-profile").display()
                ))
                .arg(format!("--screenshot={}", png.display()))
                .arg(format!(
                    "file://{}",
                    dir.join(format!("{name}.html")).display()
                ))
                .output();
        }
        let width = seen["window"]["width"].as_f64().unwrap_or(0.0);
        let height = seen["window"]["height"].as_f64().unwrap_or(0.0);
        let mut check = |ok: bool, what: &str| {
            if !ok {
                failures.push(format!("{label} at 1280x900: {what}: {seen}"));
            }
        };
        check(
            seen["scroll"]
                .as_f64()
                .is_some_and(|scroll| scroll <= width + 0.5),
            "desktop page overflows horizontally",
        );
        if details == Details::Closed {
            check(
                seen["scrollHeight"]
                    .as_f64()
                    .is_some_and(|sh| sh <= height + 2.0),
                "desktop shell scrolls the document instead of keeping fixed panes",
            );
        } else if !seen["dialog"].is_null() {
            let d = &seen["dialog"];
            let fits = matches!(
                (
                    d["left"].as_f64(),
                    d["right"].as_f64(),
                    d["top"].as_f64(),
                    d["bottom"].as_f64(),
                    d["width"].as_f64(),
                    d["height"].as_f64(),
                    d["scrollWidth"].as_f64(),
                    d["clientWidth"].as_f64(),
                    d["bodyScrollWidth"].as_f64(),
                    d["bodyClientWidth"].as_f64(),
                ),
                (
                    Some(left),
                    Some(right),
                    Some(top),
                    Some(bottom),
                    Some(wide),
                    Some(tall),
                    Some(sw),
                    Some(cw),
                    Some(bsw),
                    Some(bcw),
                ) if left >= -0.5
                    && right <= width + 0.5
                    && top >= -0.5
                    && bottom <= height + 0.5
                    && wide >= 320.0
                    && tall > 0.0
                    && sw <= cw + 0.5
                    && bsw <= bcw + 0.5
            );
            check(fits, "desktop dialog clips or overflows the viewport");
        }
    }
    if failures.is_empty() {
        std::fs::remove_dir_all(&dir).ok();
    }
    assert!(
        failures.is_empty(),
        "desktop layout or dialog invariants failed (pages in {}):\n{}",
        dir.display(),
        failures.join("\n")
    );
}
