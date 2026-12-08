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
        // The vendor's own sign-in, run in the user's terminal.
        std::fs::write(format!("{home}/credential"), CREDENTIAL).unwrap();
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
    let state = directory.path().join("state");
    std::fs::create_dir(&state).unwrap();
    std::fs::write(state.join("private-marker"), Id::new_v4().to_string()).unwrap();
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
            state: &state,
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
    // The vendor sign-in, as `agent206 backend login` runs it.
    // It runs in the agent's sandbox, as the gateway's own binary does.
    let status = a206_runtime::backends::login(&state, &backend)
        .await
        .unwrap();
    assert!(status.success());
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
            root: project_root.to_string_lossy().into(),
        },
    )
    .await
    else {
        panic!("expected the project");
    };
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
