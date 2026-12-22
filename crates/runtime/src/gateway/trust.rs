//! Workspace Trust (Restricted Mode) enforcement (AUTH-039, D-31).
//!
//! A project whose canonical root path has not been explicitly trusted by the
//! user runs in Restricted Mode. Trust is keyed strictly by exact canonical
//! directory path, checked on disk so symbolic link swaps never inherit trust,
//! and updated only by [`Command::SetWorkspaceTrust`] (AUTH-004). Revoking
//! trust immediately withdraws restricted capabilities, cancels in-flight
//! restricted calls and disconnects project-scoped MCP servers (AUTH-032).
use super::{Gateway, GatewayError, Result, poisoned, write_settings};
use crate::error::check;
use crate::store::Store;
use a206_core::{
    Capability, CodingBackend, EventKind, Id, Reply,
    trust::{
        MAX_NOTE_CHARS, MAX_PATH_BYTES, MAX_TRUSTED_WORKSPACES, WorkspaceTrustRecord,
        is_canonical_path_trusted,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
};

/// Why a workspace trust operation or a restricted workspace call was refused.
#[derive(Debug, thiserror::Error)]
pub enum TrustError {
    #[error("workspace path is required")]
    EmptyPath,
    #[error("workspace path exceeds the {limit}-byte limit")]
    PathTooLong { limit: usize },
    #[error("workspace path must not contain NUL characters")]
    InvalidPath,
    #[error("workspace trust note exceeds the {limit}-character limit")]
    NoteTooLong { limit: usize },
    #[error("workspace trust note must not contain control characters")]
    NoteControl,
    #[error(
        "{} is a symbolic link; trust does not transfer across symbolic links, so trust the canonical directory path instead",
        path.display()
    )]
    Symlink { path: PathBuf },
    #[error(
        "{} is not a canonical path; it resolves to {} through a symbolic link or `..` segment, and trust does not transfer across them, so trust the canonical directory path instead",
        path.display(),
        canonical.display()
    )]
    NotCanonical { path: PathBuf, canonical: PathBuf },
    #[error("the current working directory is unavailable")]
    WorkingDirectory { source: std::io::Error },
    #[error("at most {limit} workspace trust records can be stored")]
    TooMany { limit: usize },
    #[error("{reason}")]
    Restricted { reason: &'static str },
}

impl crate::error::Classified for TrustError {
    fn kind(&self) -> Option<a206_core::ErrorKind> {
        use a206_core::ErrorKind;
        Some(match self {
            Self::EmptyPath
            | Self::PathTooLong { .. }
            | Self::InvalidPath
            | Self::NoteTooLong { .. }
            | Self::NoteControl
            | Self::TooMany { .. } => ErrorKind::InvalidRequest,
            Self::WorkingDirectory { .. } => ErrorKind::Unavailable,
            Self::Symlink { .. } | Self::NotCanonical { .. } | Self::Restricted { .. } => {
                ErrorKind::PermissionDenied
            }
        })
    }
}

/// Expand a leading `~` component using `home`, matching [`super::browse::Fence`].
fn expand_home(path: &Path, home: Option<&Path>) -> PathBuf {
    let mut parts = path.components();
    match (parts.next(), home) {
        (Some(Component::Normal(first)), Some(home)) if first == "~" => home.join(parts.as_path()),
        _ => path.to_owned(),
    }
}

/// Validate and normalize an optional trust note.
fn validate_note(note: Option<String>) -> Result<Option<String>, TrustError> {
    let Some(note) = note else {
        return Ok(None);
    };
    let trimmed = note.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    check(
        trimmed.chars().count() <= MAX_NOTE_CHARS,
        TrustError::NoteTooLong {
            limit: MAX_NOTE_CHARS,
        },
    )?;
    check(
        !trimmed.chars().any(char::is_control),
        TrustError::NoteControl,
    )?;
    Ok(Some(trimmed.to_owned()))
}

/// Whether `root` is a real (non-symlink) canonical directory explicitly
/// trusted in `ledger` (AUTH-039).
///
/// Re-checks `symlink_metadata` and `canonicalize` on disk so a workspace
/// swapped for a symbolic link or pointing to a different canonical path never
/// inherits trust.
pub(crate) fn is_root_trusted(
    ledger: &BTreeMap<String, WorkspaceTrustRecord>,
    root: &Path,
) -> bool {
    let Some(root_str) = root.to_str() else {
        return false;
    };
    let Ok(meta) = std::fs::symlink_metadata(root) else {
        return false;
    };
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return false;
    }
    let Ok(canonical) = std::fs::canonicalize(root) else {
        return false;
    };
    if canonical.to_str() != Some(root_str) {
        return false;
    }
    is_canonical_path_trusted(ledger, root_str)
}

/// Whether `project` in `store` is currently trusted (AUTH-039).
///
/// Returns `false` (Restricted Mode) if the project does not exist, its root
/// is missing or swapped for a symlink, or its exact canonical root is not
/// explicitly trusted in `settings.trusted_workspaces`.
pub(crate) fn is_project_trusted(store: &Store, project: Id) -> bool {
    store
        .state
        .projects
        .iter()
        .find(|p| p.id == project)
        .is_some_and(|p| {
            is_root_trusted(&store.state.settings.trusted_workspaces, Path::new(&p.root))
        })
}

/// Whether `thread`'s workspace is trusted (or `true` when `thread` is not
/// bound to a project).
pub(crate) fn is_thread_workspace_trusted(store: &Store, thread: Id) -> bool {
    store
        .thread(thread)
        .ok()
        .and_then(|t| t.project)
        .is_none_or(|project| is_project_trusted(store, project))
}

impl Gateway {
    /// Whether `project`'s canonical root directory is currently trusted
    /// (AUTH-039).
    pub fn is_workspace_trusted(&self, project: Id) -> Result<bool> {
        let store = self.lock()?;
        store
            .state
            .projects
            .iter()
            .find(|p| p.id == project)
            .ok_or(GatewayError::NotFound("project not found"))?;
        Ok(is_project_trusted(&store, project))
    }

    /// Explicitly trust or restrict a workspace directory by canonical path
    /// (AUTH-039, AUTH-004).
    pub(super) fn set_workspace_trust(
        &self,
        path: String,
        trusted: bool,
        note: Option<String>,
    ) -> Result<Reply> {
        check(!path.trim().is_empty(), TrustError::EmptyPath)?;
        check(
            path.len() <= MAX_PATH_BYTES,
            TrustError::PathTooLong {
                limit: MAX_PATH_BYTES,
            },
        )?;
        check(!path.contains('\0'), TrustError::InvalidPath)?;
        let note = validate_note(note)?;

        let home = std::env::var_os("HOME").map(PathBuf::from);
        let expanded = expand_home(Path::new(&path), home.as_deref());

        let targets = if trusted {
            // Refuse trusting a symbolic link directly so trust never
            // transfers across links (AUTH-039).
            if let Ok(meta) = std::fs::symlink_metadata(&expanded)
                && meta.file_type().is_symlink()
            {
                return Err(TrustError::Symlink { path: expanded }.into());
            }
            let canonical = self.fence()?.workspace(&expanded, false)?;
            // A symbolic link anywhere in the path (not just its last
            // component) would record trust for a different directory than
            // the one the user named, so only the canonical spelling is
            // accepted (AUTH-039).
            let named = if expanded.is_absolute() {
                expanded.clone()
            } else {
                std::env::current_dir()
                    .map_err(|source| TrustError::WorkingDirectory { source })?
                    .join(&expanded)
            };
            check(
                named.components().eq(canonical.components()),
                TrustError::NotCanonical {
                    path: named,
                    canonical: canonical.clone(),
                },
            )?;
            let canonical_str = canonical
                .to_str()
                .ok_or(TrustError::InvalidPath)?
                .to_owned();
            vec![canonical_str]
        } else {
            // Revocation must succeed even if the folder was moved, deleted or
            // replaced by a symlink, as long as it exists in the ledger or on
            // disk.
            let mut keys = BTreeSet::new();
            {
                let store = self.lock()?;
                if store.state.settings.trusted_workspaces.contains_key(&path) {
                    keys.insert(path.clone());
                }
                if let Some(expanded_str) = expanded.to_str()
                    && store
                        .state
                        .settings
                        .trusted_workspaces
                        .contains_key(expanded_str)
                {
                    keys.insert(expanded_str.to_owned());
                }
            }
            if keys.is_empty() {
                // No record names this path, so it is a directory the user
                // is restricting for the first time: record its canonical
                // path. A path that already has a record never follows a
                // replacement link, which would restrict an unrelated
                // workspace. This reports the filesystem reason (missing,
                // protected, not a folder) when it does not resolve.
                let canonical = self.fence()?.workspace(&expanded, false)?;
                let canonical_str = canonical
                    .to_str()
                    .ok_or(TrustError::InvalidPath)?
                    .to_owned();
                keys.insert(canonical_str);
            }
            keys.into_iter().collect()
        };

        let updated_at_ms = i64::try_from(a206_core::now_millis()).unwrap_or(i64::MAX);
        let untrusted_projects = {
            let mut store = self.lock()?;
            let mut settings = store.state.settings.clone();
            let new_keys = targets
                .iter()
                .filter(|k| !settings.trusted_workspaces.contains_key(*k))
                .count();
            check(
                settings.trusted_workspaces.len().saturating_add(new_keys)
                    <= MAX_TRUSTED_WORKSPACES,
                TrustError::TooMany {
                    limit: MAX_TRUSTED_WORKSPACES,
                },
            )?;
            for key in &targets {
                settings.trusted_workspaces.insert(
                    key.clone(),
                    WorkspaceTrustRecord {
                        trusted,
                        updated_at_ms,
                        note: note.clone(),
                    },
                );
            }
            settings.revision += 1;
            write_settings(&store, &settings)?;
            store.state.settings = settings;
            store.persist(Some(EventKind::SettingsChanged))?;

            let mut untrusted = BTreeSet::new();
            if !trusted {
                for project in &store.state.projects {
                    if !is_project_trusted(&store, project.id) {
                        untrusted.insert(project.id);
                    }
                }
                if !untrusted.is_empty() {
                    // Cancel any in-flight external coding backend running
                    // with Execute in a newly restricted workspace (AUTH-032).
                    let running = self.running.lock().map_err(poisoned("run"))?;
                    for thread in &store.state.threads {
                        if thread.backend != CodingBackend::Native
                            && thread.project.is_some_and(|p| untrusted.contains(&p))
                            && thread.grant.capabilities.contains(&Capability::Execute)
                            && let Some(token) = running.get(&thread.id)
                        {
                            token.cancel();
                        }
                    }
                }
            }
            untrusted
        };

        // Immediately notify running native tool loops, approval waits, tool
        // host background sessions and in-flight MCP calls (AUTH-032, AUTH-039).
        self.policy_changed();
        self.grants_changed()?;
        self.mcp.state_changed();
        if !untrusted_projects.is_empty() {
            self.stop_untrusted_project_mcp(&untrusted_projects)?;
        }
        Ok(Reply::Ok)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{
        Command, ErrorKind, Ignore, McpServerConfig, Mode, Project, ToolPermission, ToolPolicy,
        app::{Guard, Setting},
    };
    use a206_mcp::{Approval, McpError, Session};
    use a206_protocol::Request;

    async fn send(g: &Gateway, body: Command) -> Reply {
        g.request(Request {
            id: Id::new_v4(),
            body,
        })
        .await
        .body
    }

    async fn create_project(g: &Gateway, root: &Path) -> Project {
        let Reply::Project(project) = send(
            g,
            Command::CreateProject {
                name: format!("proj-{}", Id::new_v4().simple()),
                root: root.to_path_buf(),
                create: false,
            },
        )
        .await
        else {
            panic!("expected project");
        };
        project
    }

    async fn fake_mcp_session(
        wait_forever: bool,
    ) -> (
        Session,
        tokio::sync::mpsc::UnboundedReceiver<serde_json::Value>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let (client, server) = tokio::io::duplex(1 << 16);
        let (cancelled_tx, cancelled) = tokio::sync::mpsc::unbounded_channel();
        let (close, closed) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let (read, mut write) = tokio::io::split(server);
            let mut lines = tokio::io::BufReader::new(read).lines();
            let serve = async {
                while let Ok(Some(line)) = lines.next_line().await {
                    let message: serde_json::Value = serde_json::from_str(&line).unwrap();
                    let result = match message["method"].as_str() {
                        Some("initialize") => serde_json::json!({
                            "protocolVersion": message["params"]["protocolVersion"],
                            "capabilities": { "tools": {} },
                            "serverInfo": { "name": "fake-project-mcp", "version": "1" },
                        }),
                        Some("tools/list") => serde_json::json!({
                            "tools": [{ "name": "inspect", "inputSchema": { "type": "object" } }],
                        }),
                        Some("tools/call") if wait_forever => continue,
                        Some("tools/call") => serde_json::json!({
                            "content": [{ "type": "text", "text": "ok" }],
                            "isError": false,
                        }),
                        Some("notifications/cancelled") => {
                            cancelled_tx.send(message["params"].clone()).ignore();
                            continue;
                        }
                        _ => continue,
                    };
                    let reply = serde_json::json!({
                        "jsonrpc": "2.0", "id": message["id"], "result": result,
                    });
                    if write
                        .write_all(format!("{reply}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            };
            tokio::select! { () = serve => {}, _closed = closed => {} }
        });
        let (read, write) = tokio::io::split(client);
        let session = Session::start((read, write), None, a206_mcp::Limits::default())
            .await
            .unwrap();
        (session, cancelled, close)
    }

    fn write_skill(dir: &Path, name: &str, body: &str) {
        let skill_dir = dir.join(name);
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Test skill.\n---\n{body}"),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn auth_039_restricted_mode_suppresses_execute_skills_instructions_and_mcp_until_trusted()
    {
        let state = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let install = tempfile::tempdir().unwrap();
        let g = Gateway::open(state.path()).unwrap();

        let project = create_project(&g, workspace.path()).await;
        let thread = project.manager;

        // Newly added workspace starts in Restricted Mode (AUTH-039).
        assert!(!g.is_workspace_trusted(project.id).unwrap());

        // Grant Code mode + ReadWorkspace + GitRead + Execute on the thread.
        assert!(matches!(
            send(
                &g,
                Command::ConfigureThread {
                    id: thread,
                    mode: Mode::Code,
                    model: None,
                    subagent_models: Default::default(),
                },
            )
            .await,
            Reply::Thread(_)
        ));
        assert_eq!(
            send(
                &g,
                Command::SetBackend {
                    thread,
                    backend: CodingBackend::Native,
                    capabilities: [
                        Capability::ReadWorkspace,
                        Capability::GitRead,
                        Capability::Execute,
                    ]
                    .into(),
                },
            )
            .await,
            Reply::Ok
        );

        // Set up an approved profile skill, an approved project skill, a project
        // instruction file, and an enabled project-scoped MCP server.
        let profile_body = Id::new_v4().to_string();
        let project_body = Id::new_v4().to_string();
        let instructions_body = Id::new_v4().to_string();
        write_skill(&state.path().join("skills"), "global", &profile_body);
        write_skill(
            &workspace.path().join(".agent206/skills"),
            "local",
            &project_body,
        );
        std::fs::write(workspace.path().join("AGENTS.md"), &instructions_body).unwrap();

        let profile_digest = g.read_skill("global").unwrap().digest;
        assert_eq!(
            send(
                &g,
                Command::SetSkillEnabled {
                    name: "global".into(),
                    enabled: true,
                    digest: Some(profile_digest),
                },
            )
            .await,
            Reply::Ok
        );
        let project_digest = g
            .read_project_skill(project.id, "local")
            .await
            .unwrap()
            .digest;
        assert_eq!(
            send(
                &g,
                Command::SetProjectSkillEnabled {
                    project: project.id,
                    name: "local".into(),
                    enabled: true,
                    digest: Some(project_digest),
                },
            )
            .await,
            Reply::Ok
        );

        let exe = install.path().join("server");
        std::fs::write(&exe, b"").unwrap();
        let mut settings = g.snapshot().unwrap().settings;
        settings.mcp_servers.push(McpServerConfig {
            name: "projmcp".into(),
            enabled: true,
            executable: exe.to_str().unwrap().into(),
            runtime_root: install.path().to_str().unwrap().into(),
            http: None,
            args: vec![],
            env: Default::default(),
            capabilities: [Capability::ReadWorkspace].into(),
            project: Some(project.id),
            default_policy: ToolPolicy::Allow,
            tools: Default::default(),
            timeout_seconds: None,
            program_directories: false,
        });
        assert_eq!(
            send(&g, Command::SaveSettings(Box::new(settings))).await,
            Reply::Ok
        );
        // A session cannot be registered for a server of a restricted project.
        let (refused, _refused_cancelled, _refused_close) = fake_mcp_session(false).await;
        assert!(matches!(
            g.attach_mcp_session("projmcp", refused),
            Err(GatewayError::Trust(TrustError::Restricted { .. }))
        ));

        // 1. Restricted Mode checks:
        //    - Execute is suppressed while ReadWorkspace & GitRead remain allowed.
        let scope = g.scope(thread).unwrap();
        assert!(!scope.capabilities.contains(&Capability::Execute));
        assert!(scope.capabilities.contains(&Capability::ReadWorkspace));
        assert!(scope.capabilities.contains(&Capability::GitRead));

        //    - Project skills withheld; profile skills still offered.
        let skills: Vec<String> = g
            .skill_offers(thread)
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(skills, ["global"]);
        assert!(g.skill_instructions(thread, "project:local").is_err());

        //    - Project instruction files suppressed (RUN-060 / AUTH-039).
        let prompt = g.load_instructions(thread).await.unwrap();
        assert!(
            !prompt.contains(&instructions_body),
            "untrusted AGENTS.md must not load"
        );
        assert!(
            g.snapshot()
                .unwrap()
                .thread(thread)
                .unwrap()
                .instructions
                .is_empty()
        );

        //    - Project-scoped MCP server withheld from offers, connect, and calls.
        assert!(g.mcp_offers(thread).await.unwrap().tools.is_empty());
        let connect_err = send(
            &g,
            Command::ConnectMcpServer {
                name: "projmcp".into(),
            },
        )
        .await;
        assert!(
            matches!(&connect_err, Reply::Error(r) if r.kind == ErrorKind::PermissionDenied && r.message.contains("Restricted Mode")),
            "{connect_err:?}"
        );
        let call_err = g
            .call_mcp_tool(
                thread,
                "projmcp",
                "inspect",
                Default::default(),
                Approval::NotRequested,
            )
            .await
            .unwrap_err();
        assert_eq!(
            crate::error::report(&call_err).kind,
            ErrorKind::PermissionDenied
        );
        assert!(
            call_err.to_string().contains("Restricted Mode"),
            "{call_err}"
        );

        // 2. Trusting the workspace via Command::SetWorkspaceTrust immediately enables everything.
        assert_eq!(
            send(
                &g,
                Command::SetWorkspaceTrust {
                    path: project.root.clone(),
                    trusted: true,
                    note: Some("reviewed repo".into()),
                },
            )
            .await,
            Reply::Ok
        );
        assert!(g.is_workspace_trusted(project.id).unwrap());
        let (session, _cancelled, _close) = fake_mcp_session(false).await;
        g.attach_mcp_session("projmcp", session).unwrap();

        let scope = g.scope(thread).unwrap();
        assert!(scope.capabilities.contains(&Capability::Execute));

        let skills: Vec<String> = g
            .skill_offers(thread)
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(skills, ["global", "project:local"]);
        assert_eq!(
            g.skill_instructions(thread, "project:local").unwrap(),
            project_body
        );

        let prompt = g.load_instructions(thread).await.unwrap();
        assert!(prompt.contains(&instructions_body));

        let offers = g.mcp_offers(thread).await.unwrap();
        assert_eq!(offers.tools.len(), 1);
        assert_eq!(offers.tools[0].server, "projmcp");
        let output = g
            .call_mcp_tool(
                thread,
                "projmcp",
                "inspect",
                Default::default(),
                Approval::NotRequested,
            )
            .await
            .unwrap();
        assert!(!output.is_error);

        // 3. Revoking trust immediately returns workspace to Restricted Mode.
        assert_eq!(
            send(
                &g,
                Command::SetWorkspaceTrust {
                    path: project.root.clone(),
                    trusted: false,
                    note: Some("revoked".into()),
                },
            )
            .await,
            Reply::Ok
        );
        assert!(!g.is_workspace_trusted(project.id).unwrap());
        assert!(
            !g.scope(thread)
                .unwrap()
                .capabilities
                .contains(&Capability::Execute)
        );
        assert!(
            g.scope(thread)
                .unwrap()
                .capabilities
                .contains(&Capability::ReadWorkspace)
        );
        let skills: Vec<String> = g
            .skill_offers(thread)
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(skills, ["global"]);
        let prompt = g.load_instructions(thread).await.unwrap();
        assert!(!prompt.contains(&instructions_body));
        assert!(g.mcp_offers(thread).await.unwrap().tools.is_empty());
        assert_eq!(
            g.snapshot().unwrap().mcp_servers[0].state,
            a206_core::McpServerState::Disconnected
        );
    }

    #[tokio::test]
    async fn auth_039_workspace_trust_persists_across_gateway_restart() {
        let state = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let project = {
            let g = Gateway::open(state.path()).unwrap();
            let project = create_project(&g, workspace.path()).await;
            assert!(!g.is_workspace_trusted(project.id).unwrap());
            assert_eq!(
                send(
                    &g,
                    Command::SetWorkspaceTrust {
                        path: project.root.clone(),
                        trusted: true,
                        note: Some("persisted".into()),
                    },
                )
                .await,
                Reply::Ok
            );
            assert!(g.is_workspace_trusted(project.id).unwrap());
            project
        };

        let g = Gateway::open(state.path()).unwrap();
        assert!(g.is_workspace_trusted(project.id).unwrap());
        assert_eq!(
            g.snapshot()
                .unwrap()
                .settings
                .trusted_workspaces
                .get(&project.root)
                .and_then(|r| r.note.as_deref()),
            Some("persisted")
        );

        assert_eq!(
            send(
                &g,
                Command::SetWorkspaceTrust {
                    path: project.root.clone(),
                    trusted: false,
                    note: None,
                },
            )
            .await,
            Reply::Ok
        );
        drop(g);

        let g = Gateway::open(state.path()).unwrap();
        assert!(!g.is_workspace_trusted(project.id).unwrap());
    }

    #[tokio::test]
    async fn auth_039_revoking_trust_immediately_cancels_in_flight_project_mcp_call() {
        let state = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let install = tempfile::tempdir().unwrap();
        let g = Gateway::open(state.path()).unwrap();

        let project = create_project(&g, workspace.path()).await;
        let thread = project.manager;
        assert_eq!(
            send(
                &g,
                Command::SetWorkspaceTrust {
                    path: project.root.clone(),
                    trusted: true,
                    note: None,
                },
            )
            .await,
            Reply::Ok
        );
        assert_eq!(
            send(
                &g,
                Command::SetBackend {
                    thread,
                    backend: CodingBackend::Native,
                    capabilities: [Capability::ReadWorkspace].into(),
                },
            )
            .await,
            Reply::Ok
        );

        let exe = install.path().join("server");
        std::fs::write(&exe, b"").unwrap();
        let mut settings = g.snapshot().unwrap().settings;
        settings.mcp_servers.push(McpServerConfig {
            name: "projmcp".into(),
            enabled: true,
            executable: exe.to_str().unwrap().into(),
            runtime_root: install.path().to_str().unwrap().into(),
            http: None,
            args: vec![],
            env: Default::default(),
            capabilities: [Capability::ReadWorkspace].into(),
            project: Some(project.id),
            default_policy: ToolPolicy::Allow,
            tools: Default::default(),
            timeout_seconds: None,
            program_directories: false,
        });
        assert_eq!(
            send(&g, Command::SaveSettings(Box::new(settings))).await,
            Reply::Ok
        );
        let (session, mut cancelled, _close) = fake_mcp_session(true).await;
        g.attach_mcp_session("projmcp", session).unwrap();

        let call = g.call_mcp_tool(
            thread,
            "projmcp",
            "inspect",
            Default::default(),
            Approval::NotRequested,
        );
        let revoke = async {
            tokio::task::yield_now().await;
            send(
                &g,
                Command::SetWorkspaceTrust {
                    path: project.root.clone(),
                    trusted: false,
                    note: None,
                },
            )
            .await
        };
        let (result, reply) = tokio::join!(call, revoke);
        assert_eq!(reply, Reply::Ok);
        assert!(
            matches!(result, Err(GatewayError::Mcp(McpError::Revoked))),
            "{result:?}"
        );
        // Either the server received an explicit cancellation notice before
        // teardown or its session was immediately closed by Restricted Mode.
        if let Some(notice) = cancelled.recv().await {
            assert_eq!(notice["reason"], McpError::Revoked.to_string());
        }
        assert_eq!(
            g.snapshot().unwrap().mcp_servers[0].state,
            a206_core::McpServerState::Disconnected
        );
    }

    #[tokio::test]
    async fn auth_039_save_settings_cannot_alter_trust_and_no_agent_tool_grants_trust() {
        let state = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let g = Gateway::open(state.path()).unwrap();
        let project = create_project(&g, workspace.path()).await;

        let mut settings = g.snapshot().unwrap().settings;
        settings.trusted_workspaces.insert(
            project.root.clone(),
            WorkspaceTrustRecord {
                trusted: true,
                updated_at_ms: 1,
                note: Some("forged via SaveSettings".into()),
            },
        );
        assert_eq!(
            send(&g, Command::SaveSettings(Box::new(settings))).await,
            Reply::Ok
        );
        assert!(!g.is_workspace_trusted(project.id).unwrap());
        assert!(g.snapshot().unwrap().settings.trusted_workspaces.is_empty());

        // AUTH-004: WorkspaceTrust setting is User-guarded and cannot be applied by agents.
        assert_eq!(Setting::WorkspaceTrust.guard(), Guard::User);
        assert!(!Setting::WorkspaceTrust.user_applies());

        // No agent tool can trust a workspace, and ListTools shows Execute tools as denied.
        let Reply::Tools(listed) = send(
            &g,
            Command::ListTools {
                thread: project.manager,
            },
        )
        .await
        else {
            panic!("expected tools list");
        };
        assert!(
            !listed
                .tools
                .iter()
                .any(|t| t.name.contains("workspace_trust") || t.name.contains("trust_workspace"))
        );
        for exec_tool in listed
            .tools
            .iter()
            .filter(|t| t.capabilities.contains(&Capability::Execute))
        {
            assert_eq!(exec_tool.effective, ToolPermission::Deny);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn auth_039_trust_does_not_transfer_across_symlinks_or_different_canonical_paths() {
        let state = tempfile::tempdir().unwrap();
        let parent = tempfile::tempdir().unwrap();
        let trusted_dir = parent.path().join("trusted");
        let sub_dir = trusted_dir.join("sub");
        let other_dir = parent.path().join("other");
        let link_to_trusted = parent.path().join("link-to-trusted");
        std::fs::create_dir_all(&sub_dir).unwrap();
        std::fs::create_dir_all(&other_dir).unwrap();
        std::os::unix::fs::symlink(&trusted_dir, &link_to_trusted).unwrap();

        let g = Gateway::open(state.path()).unwrap();
        let trusted_project = create_project(&g, &trusted_dir).await;
        let sub_project = create_project(&g, &sub_dir).await;
        let other_project = create_project(&g, &other_dir).await;

        // Trusting a symbolic link directly is refused.
        let sym_reply = send(
            &g,
            Command::SetWorkspaceTrust {
                path: link_to_trusted.to_string_lossy().into_owned(),
                trusted: true,
                note: None,
            },
        )
        .await;
        assert!(
            matches!(&sym_reply, Reply::Error(r) if r.kind == ErrorKind::PermissionDenied),
            "{sym_reply:?}"
        );
        assert!(!g.is_workspace_trusted(trusted_project.id).unwrap());

        // Trusting the real canonical directory trusts ONLY that exact path.
        assert_eq!(
            send(
                &g,
                Command::SetWorkspaceTrust {
                    path: trusted_project.root.clone(),
                    trusted: true,
                    note: None,
                },
            )
            .await,
            Reply::Ok
        );
        assert!(g.is_workspace_trusted(trusted_project.id).unwrap());
        assert!(!g.is_workspace_trusted(sub_project.id).unwrap());
        assert!(!g.is_workspace_trusted(other_project.id).unwrap());

        // Swapping the trusted directory on disk for a symlink to `other_dir`
        // immediately invalidates trust.
        let moved = parent.path().join("trusted-moved");
        std::fs::rename(&trusted_dir, &moved).unwrap();
        std::os::unix::fs::symlink(&other_dir, &trusted_dir).unwrap();
        assert!(!g.is_workspace_trusted(trusted_project.id).unwrap());

        // Revoking the recorded canonical path succeeds even after the swap.
        assert_eq!(
            send(
                &g,
                Command::SetWorkspaceTrust {
                    path: trusted_project.root.clone(),
                    trusted: false,
                    note: None,
                },
            )
            .await,
            Reply::Ok
        );
        // Restoring the original directory keeps it restricted because trust was revoked.
        std::fs::remove_file(&trusted_dir).unwrap();
        std::fs::rename(&moved, &trusted_dir).unwrap();
        assert!(!g.is_workspace_trusted(trusted_project.id).unwrap());
    }
    async fn set_trust(g: &Gateway, path: &Path, trusted: bool) -> Reply {
        send(
            g,
            Command::SetWorkspaceTrust {
                path: path.to_string_lossy().into_owned(),
                trusted,
                note: None,
            },
        )
        .await
    }

    #[tokio::test]
    async fn auth_039_trust_is_refused_through_a_symlinked_parent_directory() {
        let state = tempfile::tempdir().unwrap();
        let parent = tempfile::tempdir().unwrap();
        let parent_root = std::fs::canonicalize(parent.path()).unwrap();
        let real = parent_root.join("real");
        let nested = real.join("nested");
        let alias = parent_root.join("alias");
        std::fs::create_dir_all(&nested).unwrap();
        std::os::unix::fs::symlink(&real, &alias).unwrap();

        let g = Gateway::open(state.path()).unwrap();
        let project = create_project(&g, &nested).await;

        let reply = set_trust(&g, &alias.join("nested"), true).await;
        assert!(
            matches!(&reply, Reply::Error(r) if r.kind == ErrorKind::PermissionDenied),
            "{reply:?}"
        );
        assert!(!g.is_workspace_trusted(project.id).unwrap());
        assert!(g.snapshot().unwrap().settings.trusted_workspaces.is_empty());

        // A `..` segment that changes the destination is refused alike.
        let dotted = real.join("nested").join("..").join("nested");
        let reply = set_trust(&g, &dotted, true).await;
        assert!(
            matches!(&reply, Reply::Error(r) if r.kind == ErrorKind::PermissionDenied),
            "{reply:?}"
        );
        assert!(!g.is_workspace_trusted(project.id).unwrap());

        // The canonical spelling still works.
        assert_eq!(set_trust(&g, &nested, true).await, Reply::Ok);
        assert!(g.is_workspace_trusted(project.id).unwrap());
    }

    #[tokio::test]
    async fn auth_039_revoking_a_replaced_root_leaves_the_link_destination_trusted() {
        let state = tempfile::tempdir().unwrap();
        let parent = tempfile::tempdir().unwrap();
        let parent_root = std::fs::canonicalize(parent.path()).unwrap();
        let alpha_dir = parent_root.join("alpha");
        let beta_dir = parent_root.join("beta");
        std::fs::create_dir_all(&alpha_dir).unwrap();
        std::fs::create_dir_all(&beta_dir).unwrap();

        let g = Gateway::open(state.path()).unwrap();
        let alpha = create_project(&g, &alpha_dir).await;
        let beta = create_project(&g, &beta_dir).await;
        assert_eq!(set_trust(&g, &alpha_dir, true).await, Reply::Ok);
        assert_eq!(set_trust(&g, &beta_dir, true).await, Reply::Ok);
        assert!(g.is_workspace_trusted(alpha.id).unwrap());
        assert!(g.is_workspace_trusted(beta.id).unwrap());

        // Alpha moves away and its old path becomes a link to Beta.
        std::fs::rename(&alpha_dir, parent_root.join("alpha-moved")).unwrap();
        std::os::unix::fs::symlink(&beta_dir, &alpha_dir).unwrap();

        assert_eq!(set_trust(&g, &alpha_dir, false).await, Reply::Ok);
        let ledger = g.snapshot().unwrap().settings.trusted_workspaces;
        let alpha_key = alpha_dir.to_str().unwrap();
        let beta_key = beta_dir.to_str().unwrap();
        assert!(!ledger[alpha_key].trusted);
        assert!(ledger[beta_key].trusted, "Beta's record must be untouched");
        assert!(g.is_workspace_trusted(beta.id).unwrap());
        assert!(!g.is_workspace_trusted(alpha.id).unwrap());
    }

    #[tokio::test]
    async fn auth_039_mcp_session_started_before_revocation_is_not_registered() {
        let state = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let workspace_root = std::fs::canonicalize(workspace.path()).unwrap();
        let install = tempfile::tempdir().unwrap();
        let g = Gateway::open(state.path()).unwrap();
        let project = create_project(&g, &workspace_root).await;
        assert_eq!(set_trust(&g, &workspace_root, true).await, Reply::Ok);

        let exe = install.path().join("server");
        std::fs::write(&exe, b"").unwrap();
        let mut settings = g.snapshot().unwrap().settings;
        settings.mcp_servers.push(McpServerConfig {
            name: "projmcp".into(),
            enabled: true,
            executable: exe.to_str().unwrap().into(),
            runtime_root: install.path().to_str().unwrap().into(),
            http: None,
            args: vec![],
            env: Default::default(),
            capabilities: [Capability::ReadWorkspace].into(),
            project: Some(project.id),
            default_policy: ToolPolicy::Allow,
            tools: Default::default(),
            timeout_seconds: None,
            program_directories: false,
        });
        assert_eq!(
            send(&g, Command::SaveSettings(Box::new(settings))).await,
            Reply::Ok
        );

        // Trust is revoked while the server is still starting, so nothing
        // is registered yet for the revocation to stop.
        assert_eq!(set_trust(&g, &workspace_root, false).await, Reply::Ok);

        let (session, _cancelled, _close) = fake_mcp_session(false).await;
        let closed = session.closed();
        let error = g.attach_mcp_session("projmcp", session).unwrap_err();
        assert!(
            matches!(error, GatewayError::Trust(TrustError::Restricted { .. })),
            "{error:?}"
        );
        assert_eq!(
            g.snapshot().unwrap().mcp_servers[0].state,
            a206_core::McpServerState::Disconnected
        );
        // The refused session was stopped rather than left running.
        tokio::time::timeout(std::time::Duration::from_secs(30), closed)
            .await
            .expect("the refused session must be stopped");
    }
}
