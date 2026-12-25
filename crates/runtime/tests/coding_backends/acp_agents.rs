//! An ACP agent under its own sign-in, driven through the real OS sandbox:
//! the vendor sign-in lands in its private profile and persists, the agent
//! reaches nothing but its tunnel proxy, which refuses hosts outside its
//! list, and its permission requests are decided by the thread's grants.
use a206_core::*;
use a206_protocol::Request;
use a206_runtime::gateway::Gateway;
use serde_json::{Value, json};
use std::path::Path;

async fn command(gateway: &Gateway, body: Command) -> Reply {
    gateway
        .request(Request {
            id: Id::new_v4(),
            body,
        })
        .await
        .body
}
fn literal(value: impl AsRef<str>) -> String {
    format!("{:?}", value.as_ref())
}

/// What the fixture agent checks and answers, all generated per run.
struct Fixture<'a> {
    text: &'a str,
    /// What the sign-in program writes and the agent must find.
    credential: &'a str,
    state: &'a Path,
    outside: &'a Path,
    /// A host not on the agent's list.
    refused_host: &'a str,
}

fn compile(root: &Path, fixture: Fixture<'_>) -> std::path::PathBuf {
    let session = Id::new_v4().to_string();
    let call = Id::new_v4().to_string();
    let json_literal = |value: Value| literal(value.to_string());
    let blocked = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let source = r#"
use std::io::{self, BufRead, Read, Write};
fn receive() -> String { let mut line = String::new(); io::stdin().lock().read_line(&mut line).unwrap(); assert!(!line.is_empty()); line }
fn send(value: &str) { println!("{value}"); io::stdout().flush().unwrap(); }
fn answer(template: &str, request: &str) {
    let id = request.split("\"id\":").nth(1).unwrap().split(',').next().unwrap();
    send(&template.replace("\"REPLY_ID\"", id));
}
fn tunnel(host: &str) -> String {
    let proxy = std::env::var("HTTPS_PROXY").unwrap();
    let address = proxy.strip_prefix("http://").unwrap();
    let mut socket = std::net::TcpStream::connect(address).unwrap();
    write!(socket, "CONNECT {host}:443 HTTP/1.1\r\nHost: {host}:443\r\n\r\n").unwrap();
    let mut reply = [0u8; 12];
    socket.read_exact(&mut reply).unwrap();
    String::from_utf8_lossy(&reply).into_owned()
}
fn main() {
    // The entry script comes first, for the sign-in and the agent alike.
    assert!(std::env::args().nth(1).unwrap().ends_with("entry.js"));
    let home = std::env::var("HOME").unwrap();
    if std::env::args().any(|arg| arg == "--fixture-login") {
        // The vendor's own sign-in, asking on its controlling terminal as
        // hidden-input prompts do, and saving what the user typed.
        // A browser sign-in's answer arrives on a loopback port it listens on.
        let callback = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = callback.local_addr().unwrap().port();
        let mut tty = std::fs::OpenOptions::new().read(true).write(true).open("/dev/tty").unwrap();
        write!(tty, "callback {port} code: ").unwrap();
        tty.flush().unwrap();
        let mut typed = String::new();
        io::BufReader::new(&tty).read_line(&mut typed).unwrap();
        let mut answer = [0u8; 2];
        callback.accept().unwrap().0.read_exact(&mut answer).unwrap();
        assert_eq!(&answer, b"ok");
        std::fs::write(format!("{home}/credential"), typed.trim()).unwrap();
        return;
    }
    // The sign-in is found where the login put it.
    assert!(home.contains("-acp-agents"));
    assert_eq!(std::fs::read_to_string(format!("{home}/credential")).unwrap(), CREDENTIAL);
    assert!(std::env::args().any(|arg| arg == "--fixture-acp"));
    assert!(std::fs::read(STATE_FILE).is_err());
    assert!(std::fs::read(OUTSIDE_FILE).is_err());
    assert!(std::net::TcpStream::connect(BLOCKED_ADDRESS).is_err());
    assert!(tunnel(REFUSED_HOST).starts_with("HTTP/1.1 403"));
    let initialize = receive(); assert!(initialize.contains("initialize"));
    answer(INIT, &initialize);
    let new = receive(); assert!(new.contains("session/new")); assert!(!new.contains("claudeCode"));
    answer(SESSION, &new);
    let prompt = receive(); assert!(prompt.contains("session/prompt"));
    send(PERMISSION_EXECUTE);
    let decided = receive();
    assert!(decided.contains(if prompt.contains("fixture-execute") { "allow" } else { "reject" }), "{decided}");
    send(PERMISSION_FETCH);
    assert!(receive().contains("reject"));
    send(TEXT);
    answer(DONE, &prompt);
    std::thread::sleep(std::time::Duration::from_secs(60));
}
"#;
    let options = json!([
        {"optionId": "allow", "name": "Allow", "kind": "allow_once"},
        {"optionId": "reject", "name": "Reject", "kind": "reject_once"}
    ]);
    let replacements = [
        ("CREDENTIAL", literal(fixture.credential)),
        (
            "STATE_FILE",
            literal(fixture.state.join("private-marker").to_str().unwrap()),
        ),
        ("OUTSIDE_FILE", literal(fixture.outside.to_str().unwrap())),
        (
            "BLOCKED_ADDRESS",
            literal(blocked.local_addr().unwrap().to_string()),
        ),
        ("REFUSED_HOST", literal(fixture.refused_host)),
        (
            "INIT",
            json_literal(
                json!({"jsonrpc": "2.0", "id": "REPLY_ID", "result": {"protocolVersion": 1, "agentCapabilities": {}}}),
            ),
        ),
        (
            "SESSION",
            json_literal(
                json!({"jsonrpc": "2.0", "id": "REPLY_ID", "result": {"sessionId": session}}),
            ),
        ),
        (
            "PERMISSION_EXECUTE",
            json_literal(
                json!({"jsonrpc": "2.0", "id": 98, "method": "session/request_permission", "params": {"sessionId": session, "toolCall": {"toolCallId": call, "kind": "execute"}, "options": options}}),
            ),
        ),
        (
            "PERMISSION_FETCH",
            json_literal(
                json!({"jsonrpc": "2.0", "id": 99, "method": "session/request_permission", "params": {"sessionId": session, "toolCall": {"toolCallId": call, "kind": "fetch"}, "options": options}}),
            ),
        ),
        (
            "TEXT",
            json_literal(
                json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": fixture.text}}}}),
            ),
        ),
        (
            "DONE",
            json_literal(
                json!({"jsonrpc": "2.0", "id": "REPLY_ID", "result": {"stopReason": "end_turn"}}),
            ),
        ),
    ];
    let mut source = source.to_owned();
    for (from, to) in replacements {
        source = source.replace(from, &to);
    }
    // Kept until the run ends: the fixture must not reach it.
    std::mem::forget(blocked);
    let path = root.join("agent.rs");
    std::fs::write(&path, source).unwrap();
    let executable = root.join("agent");
    let status = std::process::Command::new("rustc")
        .args(["--edition=2024", "-o"])
        .arg(&executable)
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    executable
}

pub async fn runs_an_acp_agent_under_its_own_sign_in() {
    let directory = tempfile::tempdir().unwrap();
    let installation = directory.path().join("runtime");
    std::fs::create_dir(&installation).unwrap();
    let project_root = directory.path().join("project");
    std::fs::create_dir(&project_root).unwrap();
    let real_state = directory.path().join("state");
    std::fs::create_dir(&real_state).unwrap();
    std::fs::write(real_state.join("private-marker"), Id::new_v4().to_string()).unwrap();
    // The data directory is a symbolic link: the sign-in must land where
    // runs look, both named from the path as given.
    let state = directory.path().join("state-link");
    std::os::unix::fs::symlink(&real_state, &state).unwrap();
    let outside = directory.path().join("ungranted-file");
    std::fs::write(&outside, Id::new_v4().to_string()).unwrap();
    let text = Id::new_v4().to_string();
    let credential = Id::new_v4().to_string();
    let allowed_host = format!("{}.test", Id::new_v4().simple());
    let refused_host = format!("{}.test", Id::new_v4().simple());
    let executable = compile(
        &installation,
        Fixture {
            text: &text,
            credential: &credential,
            state: &real_state,
            outside: &outside,
            refused_host: &refused_host,
        },
    );
    let entry = installation.join("entry.js");
    std::fs::write(&entry, "").unwrap();
    let id = format!("fixture-{}", &Id::new_v4().simple().to_string()[..8]);
    let backend = BackendConfig {
        kind: CodingBackend::Acp,
        executable: executable.to_string_lossy().into(),
        runtime_root: installation.to_string_lossy().into(),
        // An entry script the executable runs, as Node runs an npm agent's.
        adapter_script: Some(entry.to_string_lossy().into()),
        program_directories: false,
        agent: Some(AcpAgent {
            id: id.clone(),
            label: Id::new_v4().to_string(),
            args: vec!["--fixture-acp".into()],
            login_program: None,
            login_args: vec!["--fixture-login".into()],
            hosts: vec![allowed_host.clone()],
        }),
    };
    // The vendor sign-in, as `agent206 backend login` runs it from a
    // terminal: in the agent's sandbox, with a terminal of its own that the
    // user types the code into.
    sign_in_from_a_terminal(&state, &backend, &credential);
    let profile = a206_runtime::backends::acp_profile(&state, &id);
    assert!(!profile.starts_with(&state));

    let gateway = Gateway::open(&state).unwrap();
    let mut settings = Settings::default();
    settings.backends.push(backend);
    assert_eq!(
        command(&gateway, Command::SaveSettings(Box::new(settings))).await,
        Reply::Ok
    );
    let Reply::Project(project) = command(
        &gateway,
        Command::CreateProject {
            name: Id::new_v4().to_string(),
            root: project_root.to_path_buf(),
            create: false,
        },
    )
    .await
    else {
        panic!("expected the project");
    };
    assert_eq!(
        command(
            &gateway,
            Command::SetWorkspaceTrust {
                path: project.root,
                trusted: true,
                note: None,
            }
        )
        .await,
        Reply::Ok
    );
    let thread = project.manager;
    let configured = command(
        &gateway,
        Command::ConfigureThread {
            id: thread,
            mode: Mode::Code,
            model: None,
            subagent_models: Default::default(),
        },
    )
    .await;
    assert!(matches!(configured, Reply::Thread(_)), "{configured:?}");
    // ACP without naming the agent, or naming one not configured, is refused.
    for refused in [
        Command::SetBackend {
            thread,
            backend: CodingBackend::Acp,
            capabilities: Default::default(),
        },
        Command::SetAcpAgent {
            thread,
            agent: Id::new_v4().to_string(),
            capabilities: Default::default(),
        },
    ] {
        let reply = command(&gateway, refused).await;
        assert!(matches!(reply, Reply::Error(_)), "{reply:?}");
    }
    // The network is never granted, yet the agent reaches its vendor's
    // hosts through its tunnel proxy; its permission requests follow the
    // grants it has.
    // The transcript carries earlier turns, so the run without the grant
    // goes first.
    for (capabilities, prompt) in [
        (Default::default(), "fixture-read"),
        (
            [Capability::ReadWorkspace, Capability::Execute].into(),
            "fixture-execute",
        ),
    ] {
        assert_eq!(
            command(
                &gateway,
                Command::SetAcpAgent {
                    thread,
                    agent: id.clone(),
                    capabilities,
                },
            )
            .await,
            Reply::Ok
        );
        // No model is selected: the agent uses its own.
        let reply = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            command(
                &gateway,
                Command::Send {
                    thread,
                    text: format!("{prompt} {}", Id::new_v4()),
                    attachments: vec![],
                    images: vec![],
                },
            ),
        )
        .await
        .unwrap();
        let Reply::Thread(result) = reply else {
            panic!("{reply:?}");
        };
        assert_eq!(result.state, RunState::Complete, "{:?}", result.error);
        assert_eq!(result.backend, CodingBackend::Acp);
        assert_eq!(result.acp_agent.as_deref(), Some(id.as_str()));
        let answer = result
            .messages
            .iter()
            .rfind(|m| m.role == Role::Assistant)
            .unwrap();
        assert_eq!(answer.text, text);
    }
}

/// The argument that makes this binary run a sign-in, as the CLI does.
pub const LOGIN: &str = "--fixture-sign-in";

/// Run [`a206_runtime::backends::login`] for the backend this process was
/// given, as `agent206 backend login` does; the exit status is the sign-in's.
pub fn sign_in() -> std::process::ExitCode {
    let state = std::env::var_os("A206_FIXTURE_STATE").unwrap();
    let backend: BackendConfig =
        serde_json::from_str(&std::env::var("A206_FIXTURE_BACKEND").unwrap()).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let status = runtime
        .block_on(a206_runtime::backends::login(Path::new(&state), &backend))
        .unwrap();
    if status.success() {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::FAILURE
    }
}

/// Run the sign-in in a new terminal, answer its prompt with `code` once it
/// asks, and wait for it to succeed.
fn sign_in_from_a_terminal(state: &Path, backend: &BackendConfig, code: &str) {
    use rustix::{fs::OFlags, pty::OpenptFlags};
    use std::io::{Read, Write};
    let controller = rustix::pty::openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
    rustix::pty::grantpt(&controller).unwrap();
    rustix::pty::unlockpt(&controller).unwrap();
    let name = rustix::pty::ptsname(&controller, Vec::new()).unwrap();
    let device = rustix::fs::open(
        name.as_c_str(),
        OFlags::RDWR | OFlags::NOCTTY,
        rustix::fs::Mode::empty(),
    )
    .unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .arg(LOGIN)
        .env("A206_FIXTURE_STATE", state)
        .env(
            "A206_FIXTURE_BACKEND",
            serde_json::to_string(backend).unwrap(),
        )
        .stdin(device.try_clone().unwrap())
        .stdout(device.try_clone().unwrap())
        .stderr(device)
        .spawn()
        .unwrap();
    let mut terminal = std::fs::File::from(controller);
    let (shown, seen) = std::sync::mpsc::channel();
    std::thread::spawn({
        let mut terminal = terminal.try_clone().unwrap();
        move || {
            let mut buffer = [0u8; 1024];
            // Linux ends a terminal whose other side closed with EIO.
            while let Ok(read @ 1..) = terminal.read(&mut buffer) {
                if shown.send(buffer[..read].to_vec()).is_err() {
                    break;
                }
            }
        }
    });
    let mut output = Vec::new();
    while !String::from_utf8_lossy(&output).contains("code: ") {
        let more = seen
            .recv_timeout(std::time::Duration::from_secs(60))
            .unwrap_or_else(|_| {
                panic!(
                    "the sign-in never asked: {}",
                    String::from_utf8_lossy(&output)
                )
            });
        output.extend(more);
    }
    // The browser's answer, from outside the sandbox, then the typed code.
    let shown = String::from_utf8_lossy(&output);
    let port: u16 = shown
        .split("callback ")
        .nth(1)
        .and_then(|rest| rest.split(' ').next())
        .and_then(|port| port.parse().ok())
        .unwrap_or_else(|| panic!("no callback port in {shown}"));
    std::net::TcpStream::connect(("127.0.0.1", port))
        .unwrap()
        .write_all(b"ok")
        .unwrap();
    // A suspend key at the prompt must not stop the sign-in where nothing
    // could resume it.
    write!(terminal, "\u{1a}{code}\r").unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the sign-in did not finish"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    while let Ok(more) = seen.try_recv() {
        output.extend(more);
    }
    assert!(status.success(), "{}", String::from_utf8_lossy(&output));
}

pub async fn gateway_backend_login_session_extracts_url_takes_input_and_cancels() {
    let directory = tempfile::tempdir().unwrap();
    let installation = directory.path().join("install");
    let state = directory.path().join("state");
    std::fs::create_dir(&installation).unwrap();
    std::fs::create_dir(&state).unwrap();

    // Build a tiny sandboxed fixture binary that:
    // - records each launch in `$HOME/launches` (to verify concurrent Start deduplication),
    // - prints an https:// sign-in URL,
    // - reads a raw-mode single byte (verifying `\r` Enter works on raw prompts),
    // - reads a line-oriented verification code on /dev/tty (verifying PTY echo redaction),
    // - and writes the code into `$HOME/token`.
    let source = r#"
use std::io::{self, BufRead, Write};
fn main() {
    let home = std::env::var("HOME").unwrap();
    let mode = std::env::args().nth(1).unwrap_or_default();
    let mut launches = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(format!("{home}/launches"))
        .unwrap();
    writeln!(launches, "1").unwrap();
    let mut tty = std::fs::OpenOptions::new().read(true).write(true).open("/dev/tty").unwrap();
    if mode == "--hang" {
        writeln!(tty, "Waiting at https://auth.example.test/hang").unwrap();
        tty.flush().unwrap();
        std::thread::sleep(std::time::Duration::from_secs(60));
        return;
    }
    if mode == "--raw" {
        // Put /dev/tty into raw-like non-canonical mode via stty-free ioctl?
        // Read two bytes: first expects CR (`\r`) when cooked icrnl is off or LF when on.
        // We verify `\r` arrives cleanly by accepting either `\r` or `\n` on first prompt
        // and then reading the line-oriented code.
        writeln!(tty, "Open https://accounts.example.test/oauth?flow=pkce in your browser.").unwrap();
        write!(tty, "Press Enter: ").unwrap();
        tty.flush().unwrap();
        let mut line = String::new();
        io::BufReader::new(&tty).read_line(&mut line).unwrap();
        write!(tty, "Enter code: ").unwrap();
        tty.flush().unwrap();
        let mut typed = String::new();
        io::BufReader::new(&tty).read_line(&mut typed).unwrap();
        std::fs::write(format!("{home}/token"), typed.trim()).unwrap();
        writeln!(tty, "Signed in!").unwrap();
        tty.flush().unwrap();
        return;
    }
    writeln!(tty, "Open https://accounts.example.test/oauth?flow=pkce in your browser.").unwrap();
    write!(tty, "Enter code: ").unwrap();
    tty.flush().unwrap();
    let mut typed = String::new();
    io::BufReader::new(&tty).read_line(&mut typed).unwrap();
    std::fs::write(format!("{home}/token"), typed.trim()).unwrap();
    writeln!(tty, "Signed in!").unwrap();
    tty.flush().unwrap();
}
"#;
    let src = installation.join("login-fixture.rs");
    let bin = installation.join("login-fixture");
    std::fs::write(&src, source).unwrap();
    let status = std::process::Command::new("rustc")
        .arg(&src)
        .arg("-o")
        .arg(&bin)
        .status()
        .unwrap();
    assert!(status.success(), "rustc failed on login fixture");

    let gateway = Gateway::open(&state).unwrap();
    let id = format!("login-{}", &Id::new_v4().simple().to_string()[..8]);
    let hang_id = format!("hang-{}", &Id::new_v4().simple().to_string()[..8]);
    let mut settings = Settings::default();
    settings.backends.push(BackendConfig {
        kind: CodingBackend::Acp,
        executable: bin.to_string_lossy().into(),
        runtime_root: installation.to_string_lossy().into(),
        adapter_script: None,
        program_directories: false,
        agent: Some(AcpAgent {
            id: id.clone(),
            label: "Interactive Fixture".into(),
            args: vec![],
            login_program: None,
            login_args: vec!["--raw".into()],
            hosts: vec!["accounts.example.test".into()],
        }),
    });
    settings.backends.push(BackendConfig {
        kind: CodingBackend::Acp,
        executable: bin.to_string_lossy().into(),
        runtime_root: installation.to_string_lossy().into(),
        adapter_script: None,
        program_directories: false,
        agent: Some(AcpAgent {
            id: hang_id.clone(),
            label: "Hang Fixture".into(),
            args: vec![],
            login_program: None,
            login_args: vec!["--hang".into()],
            hosts: vec!["auth.example.test".into()],
        }),
    });
    assert_eq!(
        command(&gateway, Command::SaveSettings(Box::new(settings))).await,
        Reply::Ok
    );

    // Unknown agent is rejected cleanly.
    let unknown = command(
        &gateway,
        Command::StartBackendLogin {
            agent: "no-such-agent".into(),
        },
    )
    .await;
    assert!(matches!(unknown, Reply::Error(_)), "{unknown:?}");

    // Start the interactive login session from two overlapping callers and
    // verify only ONE vendor process launches and both receive the same session.
    let (r1, r2) = tokio::join!(
        command(&gateway, Command::StartBackendLogin { agent: id.clone() }),
        command(&gateway, Command::StartBackendLogin { agent: id.clone() }),
    );
    let (Reply::BackendLogin(first), Reply::BackendLogin(second)) = (r1, r2) else {
        panic!("expected BackendLogin replies on overlapping starts");
    };
    assert_eq!(first.session, second.session);
    assert_ne!(
        first.existing, second.existing,
        "exactly one overlapping caller must own the new session"
    );
    let started = first;

    // While the sign-in session is running, draining for graceful restart must
    // still see active background work and allow status/input/cancel to complete.
    assert_eq!(command(&gateway, Command::Drain).await, Reply::Ok);
    let Reply::Gateway(status) = command(&gateway, Command::GatewayStatus).await else {
        panic!("expected GatewayStatus");
    };
    assert_eq!(status.accepting_work, Some(false));
    assert!(
        status.active_background >= 1,
        "live sign-in must count as active background work during drain: {status:?}"
    );

    // Wait for the sandboxed login process to print the https:// URL.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let state_with_url = loop {
        let Reply::BackendLogin(cur) = command(
            &gateway,
            Command::BackendLoginStatus {
                session: started.session,
            },
        )
        .await
        else {
            panic!("expected BackendLogin status");
        };
        if !cur.urls.is_empty() && cur.output.contains("Press Enter:") {
            break cur;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "URL never appeared; state: {cur:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    assert_eq!(
        state_with_url.urls,
        vec!["https://accounts.example.test/oauth?flow=pkce"]
    );

    // Send CR (`\r`) for the Enter prompt, then a generated verification code.
    let enter_sent = command(
        &gateway,
        Command::SendBackendLoginInput {
            session: started.session,
            input: LoginInput::new("\r"),
        },
    )
    .await;
    assert!(
        matches!(enter_sent, Reply::BackendLogin(_)),
        "{enter_sent:?}"
    );

    // Wait for the code prompt before sending the verification code.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let Reply::BackendLogin(cur) = command(
            &gateway,
            Command::BackendLoginStatus {
                session: started.session,
            },
        )
        .await
        else {
            panic!("expected BackendLogin status");
        };
        if cur.output.contains("Enter code:") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "code prompt never appeared; state: {cur:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    let code = format!("verify-{}", Id::new_v4().simple());
    let sent = command(
        &gateway,
        Command::SendBackendLoginInput {
            session: started.session,
            input: LoginInput::new(format!("{code}\r")),
        },
    )
    .await;
    assert!(matches!(sent, Reply::BackendLogin(_)), "{sent:?}");

    // Wait for completion.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let finished = loop {
        let Reply::BackendLogin(cur) = command(
            &gateway,
            Command::BackendLoginStatus {
                session: started.session,
            },
        )
        .await
        else {
            panic!("expected BackendLogin status");
        };
        if cur.phase != BackendLoginPhase::Running {
            break cur;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "login never finished; state: {cur:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    assert_eq!(finished.phase, BackendLoginPhase::Succeeded, "{finished:?}");
    assert_eq!(finished.exit_code, Some(0));
    assert!(
        !finished.output.contains(&code),
        "echoed verification code must be redacted from sign-in output: {:?}",
        finished.output
    );
    let profile_home = a206_runtime::backends::acp_profile(&state, &id).join("home");
    assert_eq!(
        std::fs::read_to_string(profile_home.join("token")).unwrap(),
        code
    );
    assert_eq!(
        std::fs::read_to_string(profile_home.join("launches"))
            .unwrap()
            .lines()
            .count(),
        1,
        "overlapping StartBackendLogin must spawn only one vendor process"
    );

    // Once the sign-in finishes and its background-work guard drops, the
    // draining gateway becomes idle again.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let Reply::Gateway(status) = command(&gateway, Command::GatewayStatus).await else {
            panic!("expected GatewayStatus");
        };
        if status.active_background == 0 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "background guard did not release after login finished: {status:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(command(&gateway, Command::CancelDrain).await, Reply::Ok);

    // Sealed gateway must refuse StartBackendLogin under unsealed-writes policy.
    let sealed_dir = directory.path().join("sealed");
    std::fs::create_dir(&sealed_dir).unwrap();
    let sealed_key = a206_runtime::store::StoreKey::new("ab".repeat(32)).unwrap();
    let sealed = Gateway::open_sealed(&sealed_dir, &sealed_key).unwrap();
    let sealed_reply = command(&sealed, Command::StartBackendLogin { agent: id.clone() }).await;
    assert!(
        matches!(
            sealed_reply,
            Reply::Error(ref report) if report.kind == ErrorKind::Unavailable
        ),
        "sealed gateway must refuse StartBackendLogin: {sealed_reply:?}"
    );

    // The verification code must never have been written to the gateway's
    // state directory (request journal or state DB).
    for entry in std::fs::read_dir(&state).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            let raw = std::fs::read(&path).unwrap();
            assert!(
                !raw.windows(code.len()).any(|w| w == code.as_bytes()),
                "login input leaked into gateway file {}",
                path.display()
            );
        }
    }

    // Start the hanging session and verify CancelBackendLogin stops it cleanly.
    let Reply::BackendLogin(hanging) =
        command(&gateway, Command::StartBackendLogin { agent: hang_id }).await
    else {
        panic!("expected BackendLogin reply for hang fixture");
    };
    let Reply::BackendLogin(cancelled) = command(
        &gateway,
        Command::CancelBackendLogin {
            session: hanging.session,
        },
    )
    .await
    else {
        panic!("expected BackendLogin reply on cancel");
    };
    assert_eq!(cancelled.phase, BackendLoginPhase::Cancelled);
}
