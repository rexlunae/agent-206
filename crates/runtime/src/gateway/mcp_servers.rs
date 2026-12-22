//! Gateway side of the MCP client. The gateway owns every server session and
//! offers a server's tools to a thread only within that thread's grants; see
//! [`a206_mcp::authorize`]. Sessions are runtime state: a gateway restart
//! leaves every server disconnected until it is used or connected again.
use super::{Gateway, GatewayError, Result, poisoned};
use crate::error::check;
use crate::store::Store;
use a206_core::*;
use a206_mcp::{Approval, McpError, Session, ToolOutput};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, Weak},
    time::Duration,
};
use tokio::sync::watch;

mod primitives;
mod remote;

pub use primitives::McpAppBridgeOutcome;

pub(super) struct McpServers {
    sessions: Mutex<BTreeMap<String, Arc<Session>>>,
    /// Servers starting now. Each start holds the sender, so waiters learn
    /// when it ends, and its failure if it failed.
    starting: Mutex<BTreeMap<String, watch::Receiver<Option<ErrorReport>>>>,
    /// Servers the user disconnected; they start again only on request.
    stopped: Mutex<BTreeSet<String>>,
    /// Signalled after every state change, so in-flight calls re-check
    /// whether their thread may still make them.
    changes: watch::Sender<()>,
}
impl Default for McpServers {
    fn default() -> Self {
        Self {
            sessions: Default::default(),
            starting: Default::default(),
            stopped: Default::default(),
            changes: watch::Sender::new(()),
        }
    }
}
impl McpServers {
    fn remove(&self, name: &str) -> Result<()> {
        if let Some(session) = self
            .sessions
            .lock()
            .map_err(poisoned("MCP sessions"))?
            .remove(name)
        {
            session.stop();
        }
        Ok(())
    }
    fn stop_all(&self) -> Result<()> {
        let sessions =
            std::mem::take(&mut *self.sessions.lock().map_err(poisoned("MCP sessions"))?);
        for session in sessions.values() {
            session.stop();
        }
        Ok(())
    }
    fn is_stopped(&self, name: &str) -> Result<bool> {
        Ok(self
            .stopped
            .lock()
            .map_err(poisoned("MCP sessions"))?
            .contains(name))
    }
    /// Claim the right to start `name`, or learn of the start under way.
    fn claim(&self, name: &str) -> Result<Claim<'_>> {
        let mut starting = self.starting.lock().map_err(poisoned("MCP sessions"))?;
        if let Some(done) = starting.get(name) {
            return Ok(Claim::Wait(done.clone()));
        }
        let (outcome, done) = watch::channel(None);
        starting.insert(name.to_owned(), done);
        Ok(Claim::Start(Starting {
            servers: self,
            name: name.to_owned(),
            outcome,
        }))
    }
}

enum Claim<'a> {
    Start(Starting<'a>),
    /// Carries the other start's failure, or closes when it succeeds.
    Wait(watch::Receiver<Option<ErrorReport>>),
}

/// Releases a server's start claim however the start ends.
struct Starting<'a> {
    servers: &'a McpServers,
    name: String,
    outcome: watch::Sender<Option<ErrorReport>>,
}
impl Drop for Starting<'_> {
    fn drop(&mut self) {
        if let Ok(mut starting) = self.servers.starting.lock() {
            starting.remove(&self.name);
        }
    }
}

/// What discovery found for one server.
enum Discovered {
    Session(Arc<Session>),
    /// The user disconnected it.
    Stopped,
    /// A start this discovery waited for failed; its caller recorded why.
    Failed(ErrorReport),
}

/// A tool a thread may be offered, with the policy its calls follow.
#[derive(Debug, Clone, PartialEq)]
pub struct McpOffer {
    pub server: String,
    pub tool: McpToolInfo,
    /// [`ToolPolicy::Ask`] tools need [`Approval::Approved`] for every call;
    /// [`ToolPolicy::Deny`] tools are listed so clients can show them, and are
    /// never callable.
    pub policy: ToolPolicy,
    /// The authority the server process holds. A caller needs all of it.
    pub capabilities: BTreeSet<Capability>,
}
/// Tools a thread may be offered, and servers it may use that failed to start.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct McpOffers {
    pub tools: Vec<McpOffer>,
    pub unavailable: Vec<(String, ErrorReport)>,
}

/// The gateway's MCP client: the server sessions and the state they report
/// to. It holds no approvals, runs or vault handle, so the run engine's MCP
/// tool host (`crate::mcp_tools`) is given exactly this authority.
#[derive(Clone)]
pub(crate) struct McpClient {
    store: Arc<Mutex<Store>>,
    servers: Arc<McpServers>,
    /// The gateway's broker pairing, read for each remote server exchange.
    pairing: Arc<Mutex<Option<super::Paired>>>,
}

impl Gateway {
    /// Check new MCP entries against the current state and build their status:
    /// an entry that changed, or is newly enabled, starts disconnected, as does
    /// one given `programs` when that list changed, since its session stops.
    pub(super) fn mcp_statuses(
        state: &Snapshot,
        servers: &[McpServerConfig],
        programs: &[PathBuf],
    ) -> Result<Vec<McpServerStatus>> {
        a206_mcp::validate(servers)?;
        for server in servers {
            if let Some(project) = server.project {
                check(
                    state.projects.iter().any(|p| p.id == project),
                    GatewayError::Invalid("an MCP server is bound to an unknown project"),
                )?;
            }
        }
        Ok(servers
            .iter()
            .map(|server| {
                let unchanged = server.enabled
                    && state.settings.mcp_servers.contains(server)
                    && granted(server, &state.settings.program_directories)
                        == granted(server, programs);
                state
                    .mcp_servers
                    .iter()
                    .find(|status| unchanged && status.name == server.name)
                    .cloned()
                    .unwrap_or_else(|| McpServerStatus {
                        name: server.name.clone(),
                        ..Default::default()
                    })
            })
            .collect())
    }

    /// After settings are saved, stop sessions whose entry changed, was removed
    /// or was disabled, and those given program directories when that list
    /// changed. Their next start uses the new settings.
    pub(super) fn stop_changed_mcp(
        &self,
        previous: &[McpServerConfig],
        servers: &[McpServerConfig],
        programs_changed: bool,
    ) -> Result<()> {
        let withdrawn: Vec<&McpServerConfig> = previous
            .iter()
            .filter(|old| {
                !servers.iter().any(|s| s == *old && s.enabled)
                    || (programs_changed && old.program_directories)
            })
            .collect();
        if !withdrawn.is_empty() {
            // Running calls and approval waits re-check that their tool is
            // still offered under the new entry. Signalled before the
            // sessions close, so a call that fails because its session closed
            // is already known to be withdrawn.
            self.policy_changed();
        }
        for old in withdrawn {
            self.mcp.servers.remove(&old.name)?;
            self.mcp
                .servers
                .stopped
                .lock()
                .map_err(poisoned("MCP sessions"))?
                .remove(&old.name);
        }
        Ok(())
    }

    /// Stop live sessions of project-scoped MCP servers whose project is no
    /// longer trusted (AUTH-039, AUTH-032).
    pub(super) fn stop_untrusted_project_mcp(&self, untrusted: &BTreeSet<Id>) -> Result<()> {
        let names: Vec<String> = {
            let store = self.lock()?;
            store
                .state
                .settings
                .mcp_servers
                .iter()
                .filter(|server| server.project.is_some_and(|p| untrusted.contains(&p)))
                .map(|server| server.name.clone())
                .collect()
        };
        for name in names {
            self.mcp.servers.remove(&name)?;
            self.mcp
                .set_status(&name, |status| {
                    if status.state != McpServerState::Disconnected {
                        status.state = McpServerState::Disconnected;
                        status.failure = None;
                    }
                })
                .ignore_missing()?;
        }
        Ok(())
    }

    /// Start an enabled server in its sandbox at the user's request.
    pub(super) async fn connect_mcp(&self, name: &str) -> Result<()> {
        self.mcp.config(name)?;
        let Claim::Start(claim) = self.mcp.servers.claim(name)? else {
            return Err(GatewayError::Conflict(
                "this MCP server is already starting",
            ));
        };
        self.mcp
            .servers
            .stopped
            .lock()
            .map_err(poisoned("MCP sessions"))?
            .remove(name);
        self.mcp.start(name, claim).await
    }

    /// Stop a server; it stays stopped until the user connects it again.
    pub(super) fn disconnect_mcp(&self, name: &str) -> Result<()> {
        self.mcp.config(name)?;
        {
            // Under the state lock, so a start in progress either sees this
            // or registers its session before the removal below.
            let _store = self.lock()?;
            self.mcp
                .servers
                .stopped
                .lock()
                .map_err(poisoned("MCP sessions"))?
                .insert(name.to_owned());
        }
        // Running calls and approval waits re-check that their tool is still
        // offered, which it no longer is. Signalled before the session closes,
        // so a call that fails because it closed is known to be withdrawn.
        self.policy_changed();
        self.mcp.servers.remove(name)?;
        self.mcp.set_status(name, |status| {
            status.state = McpServerState::Disconnected;
            status.failure = None;
        })
    }

    /// MCP tools `thread` may be offered, for the run engine to present to a
    /// model. Enabled servers the user has not disconnected start on first use;
    /// a server that fails to start is reported in `unavailable`, never dropped.
    /// Tools the entry denies are included with their policy, for display.
    pub async fn mcp_offers(&self, thread: Id) -> Result<McpOffers> {
        self.mcp.offers(thread, None).await
    }

    /// Call one MCP tool for `thread`. Authorization uses the thread's current
    /// grant and the server's current entry, never what was offered earlier,
    /// and is checked again after every state change while the call runs: a
    /// call the thread may no longer make is cancelled with
    /// [`McpError::Revoked`]. Dropping the future cancels the call at the
    /// server too.
    pub async fn call_mcp_tool(
        &self,
        thread: Id,
        server: &str,
        tool: &str,
        arguments: serde_json::Map<String, serde_json::Value>,
        approval: Approval,
    ) -> Result<ToolOutput> {
        self.mcp
            .call(thread, server, tool, arguments, approval)
            .await
    }
}

/// Test support, never compiled into the application: launching a server
/// needs its sandbox (and, on Linux, the launching binary as the sandbox
/// helper), so this crate's tests serve a fixture in process and attach its
/// session here.
#[cfg(any(test, feature = "test-support"))]
impl Gateway {
    /// Connect the configured, enabled server `name` to `session`, an
    /// initialized session the caller serves itself, as if it had been
    /// launched in its sandbox. Authorization of offers and calls is
    /// unchanged.
    pub fn attach_mcp_session(&self, name: &str, session: Session) -> Result<()> {
        let config = self.mcp.config(name)?;
        check(config.enabled, McpError::Disabled)?;
        let Claim::Start(_claim) = self.mcp.servers.claim(name)? else {
            return Err(GatewayError::Conflict(
                "this MCP server is already starting",
            ));
        };
        self.mcp
            .servers
            .stopped
            .lock()
            .map_err(poisoned("MCP sessions"))?
            .remove(name);
        self.mcp.servers.remove(name)?;
        let launch = self.mcp.launch(name)?;
        self.mcp.register(name, &launch, session)
    }
}

#[cfg(test)]
impl Gateway {
    pub(crate) fn mcp_client(&self) -> McpClient {
        self.mcp.clone()
    }
}

/// The settings a server start reads.
#[derive(Debug, PartialEq)]
struct Launch {
    config: McpServerConfig,
    /// The program directories the entry is given.
    programs: Vec<PathBuf>,
}

impl Launch {
    fn read(store: &Store, name: &str) -> Result<Self> {
        let settings = &store.state.settings;
        let config = settings
            .mcp_servers
            .iter()
            .find(|s| s.name == name)
            .cloned()
            .ok_or(GatewayError::NotFound("MCP server is not configured"))?;
        let programs = granted(&config, &settings.program_directories).to_vec();
        Ok(Self { config, programs })
    }

    /// Whether `name` still has these settings in `store`.
    fn current(&self, store: &Store, name: &str) -> bool {
        let settings = &store.state.settings;
        settings.mcp_servers.iter().find(|s| s.name == name) == Some(&self.config)
            && granted(&self.config, &settings.program_directories) == self.programs
    }
}

/// The program directories `server` is given from the settings' `programs`.
fn granted<'a>(server: &McpServerConfig, programs: &'a [PathBuf]) -> &'a [PathBuf] {
    if server.program_directories {
        programs
    } else {
        &[]
    }
}

impl McpClient {
    pub(super) fn new(
        store: Arc<Mutex<Store>>,
        pairing: Arc<Mutex<Option<super::Paired>>>,
    ) -> Self {
        Self {
            store,
            servers: Arc::default(),
            pairing,
        }
    }
    fn lock(&self) -> Result<MutexGuard<'_, Store>> {
        self.store.lock().map_err(poisoned("state"))
    }
    /// Grants, settings or threads may have changed.
    pub(super) fn state_changed(&self) {
        self.servers.changes.send_replace(());
    }
    pub(super) fn stop_all(&self) -> Result<()> {
        self.servers.stop_all()
    }

    fn set_status(&self, name: &str, update: impl FnOnce(&mut McpServerStatus)) -> Result<()> {
        set_status(&self.store, name, update)
    }

    fn config(&self, name: &str) -> Result<McpServerConfig> {
        self.lock()?
            .state
            .settings
            .mcp_servers
            .iter()
            .find(|s| s.name == name)
            .cloned()
            .ok_or(GatewayError::NotFound("MCP server is not configured"))
    }

    /// Start a claimed server and record its tools. Callers waiting on the
    /// claim learn of a failure.
    async fn start(&self, name: &str, claim: Starting<'_>) -> Result<()> {
        let result = self.start_claimed(name).await;
        if let Err(error) = &result {
            claim
                .outcome
                .send_replace(Some(crate::error::report(error)));
        }
        result
    }

    /// What a start of `name` reads: its entry and the program directories it
    /// is given.
    fn launch(&self, name: &str) -> Result<Launch> {
        Launch::read(&*self.lock()?, name)
    }

    async fn start_claimed(&self, name: &str) -> Result<()> {
        {
            let store = self.lock()?;
            let launch = Launch::read(&store, name)?;
            check(launch.config.enabled, McpError::Disabled)?;
            if let Some(project) = launch.config.project {
                check(
                    super::trust::is_project_trusted(&store, project),
                    super::trust::TrustError::Restricted {
                        reason: "project-scoped MCP server cannot start in Workspace Trust Restricted Mode; trust this workspace first",
                    },
                )?;
            }
        }
        self.servers.remove(name)?;
        let (launch, project_root, state_root) = {
            // Read under the lock that records Connecting, so a save cannot
            // land between them and be overwritten by this start.
            let mut store = self.lock()?;
            let launch = Launch::read(&store, name)?;
            check(launch.config.enabled, McpError::Disabled)?;
            if let Some(project) = launch.config.project {
                check(
                    super::trust::is_project_trusted(&store, project),
                    super::trust::TrustError::Restricted {
                        reason: "project-scoped MCP server cannot start in Workspace Trust Restricted Mode; trust this workspace first",
                    },
                )?;
            }
            let project_root = launch
                .config
                .project
                .map(|id| super::project_root(&store, id))
                .transpose()?;
            update_status(&mut store, name, |status| {
                *status = McpServerStatus {
                    name: name.into(),
                    state: McpServerState::Connecting,
                    ..Default::default()
                }
            })?;
            (launch, project_root, store.root.clone())
        };
        let Launch { config, programs } = &launch;
        let started = async {
            if let Some(http) = &config.http {
                let carrier = remote::BrokerCarrier {
                    root: state_root.clone(),
                    pairing: self.pairing.clone(),
                    credential: http.credential.clone(),
                };
                return Ok(a206_mcp::http::connect(
                    Arc::new(carrier),
                    &http.url,
                    a206_mcp::Limits::default(),
                )
                .await?);
            }
            // Checked again: the directories may have changed since they were saved.
            let mut hidden = a206_sandbox::hidden_home_paths();
            hidden.push(state_root.clone());
            let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
            let mounted = crate::exec_tool::programs::validate(
                programs,
                &[],
                &hidden,
                home.as_deref(),
                &state_root,
            )?;
            Ok::<_, GatewayError>(
                a206_mcp::spawn(
                    config,
                    project_root.as_deref(),
                    &state_root,
                    &mounted,
                    a206_mcp::Limits::default(),
                )
                .await?,
            )
        };
        let session = match started.await {
            Ok(session) => session,
            Err(error) => {
                let report = crate::error::report(&error);
                let mut store = self.lock()?;
                // A save since this start read its settings reset the status;
                // this failure belongs to settings no longer in use.
                if launch.current(&store, name) {
                    update_status(&mut store, name, |status| {
                        status.state = McpServerState::Failed;
                        status.failure = Some(report);
                    })?;
                }
                return Err(error);
            }
        };
        self.register(name, &launch, session)
    }

    /// Record `session`, started from `launch`, as the live session of `name`,
    /// unless the user changed or disconnected the server, or changed the
    /// directories it is given, since `launch` was read.
    fn register(&self, name: &str, launch: &Launch, session: Session) -> Result<()> {
        let server = session.server().map(str::to_owned);
        let tools = session.current_tools();
        let resources = session.resources();
        let prompts = session.prompts();
        // An optional catalog that failed to list leaves the session usable;
        // its failure is reported beside the (empty) summary.
        let catalog_failures = session.take_catalog_failures();
        let resources_failure = catalog_failures
            .resources
            .map(|error| crate::error::handle("list_mcp_resources_at_startup", &error));
        let prompts_failure = catalog_failures
            .prompts
            .map(|error| crate::error::handle("list_mcp_prompts_at_startup", &error));
        let session = Arc::new(session);
        {
            // Under the state lock, which settings saves, disconnects and
            // session-end handling also take, so none interleaves with this.
            let mut store = self.lock()?;
            // The user may have changed or disconnected the server while it started.
            if self.servers.is_stopped(name)? || !launch.current(&store, name) {
                drop(store);
                session.stop();
                self.set_status(name, |status| status.state = McpServerState::Disconnected)
                    .ignore_missing()?;
                return Err(GatewayError::Conflict(
                    "the MCP server was changed or disconnected while it started; connect it again",
                ));
            }
            // Trust may have been revoked while the server started, after
            // the start checked it but before this session could be found
            // and stopped by the revocation (AUTH-039, AUTH-032).
            if let Some(project) = launch.config.project
                && !super::trust::is_project_trusted(&store, project)
            {
                drop(store);
                session.stop();
                self.set_status(name, |status| status.state = McpServerState::Disconnected)
                    .ignore_missing()?;
                return Err(super::trust::TrustError::Restricted {
                    reason: "project-scoped MCP server cannot start in Workspace Trust Restricted Mode; trust this workspace first",
                }
                .into());
            }
            self.servers
                .sessions
                .lock()
                .map_err(poisoned("MCP sessions"))?
                .insert(name.to_owned(), session.clone());
            update_status(&mut store, name, |status| {
                status.state = McpServerState::Connected;
                status.server = server;
                status.tools = tools;
                status.resources = resources;
                status.prompts = prompts;
                status.resources_failure = resources_failure;
                status.prompts_failure = prompts_failure;
                status.failure = None;
            })?;
        }
        self.watch(name, &session);
        self.watch_notifications(name, &session);
        Ok(())
    }

    /// Mark the server failed if its session ends without the gateway
    /// stopping it: the process exited or closed its pipe.
    fn watch(&self, name: &str, session: &Arc<Session>) {
        let closed = session.closed();
        let session = Arc::downgrade(session);
        // Weak, so a dropped gateway does not stay alive for its sessions.
        let servers = Arc::downgrade(&self.servers);
        let store = self.store.clone();
        let name = name.to_owned();
        // Detached on purpose: it ends when the session does, and every
        // session ends when stopped, replaced or dropped with the gateway.
        tokio::spawn(async move {
            closed.await;
            let report = crate::error::report(&GatewayError::from(McpError::Exited));
            if let Err(error) = session_ended(&servers, &store, &name, &session, report) {
                crate::error::handle("mcp_session_ended", &error);
            }
        });
    }

    /// A live session for an enabled server, starting it if needed.
    /// Concurrent callers share one start and its outcome.
    async fn ensure_session(&self, name: &str) -> Result<Discovered> {
        let mut attempted = false;
        loop {
            if let Some(session) = self.session(name)? {
                return Ok(Discovered::Session(session));
            }
            if self.servers.is_stopped(name)? {
                return Ok(Discovered::Stopped);
            }
            match self.servers.claim(name)? {
                Claim::Wait(mut done) => {
                    let entry = self.launch(name).ok();
                    // A failure is sent; a success just closes the channel.
                    if done.changed().await.is_ok()
                        && let Some(report) = done.borrow_and_update().clone()
                    {
                        // A start the user cut short by disconnecting or
                        // changing the server is not this server's failure.
                        if self.servers.is_stopped(name)? {
                            return Ok(Discovered::Stopped);
                        }
                        if self.launch(name).ok() != entry {
                            continue;
                        }
                        return Ok(Discovered::Failed(report));
                    }
                    attempted = true;
                }
                // Started, but the session was gone by the time we looked.
                Claim::Start(_) if attempted => return Err(McpError::Exited.into()),
                Claim::Start(claim) => {
                    attempted = true;
                    self.start(name, claim).await?;
                }
            }
        }
    }

    /// Every tool of each enabled server `thread` may use, starting servers
    /// on first use. With a `ceiling`, a server holding any capability
    /// outside it is skipped like one the thread's own grant does not cover:
    /// it is neither listed nor started.
    pub(crate) async fn offers(
        &self,
        thread: Id,
        ceiling: Option<&BTreeSet<Capability>>,
    ) -> Result<McpOffers> {
        let (caller, servers, trusted_projects) = {
            let store = self.lock()?;
            let trusted_projects: BTreeSet<Id> = store
                .state
                .settings
                .mcp_servers
                .iter()
                .filter_map(|s| s.project)
                .filter(|&project| super::trust::is_project_trusted(&store, project))
                .collect();
            (
                store.thread(thread)?.clone(),
                store.state.settings.mcp_servers.clone(),
                trusted_projects,
            )
        };
        let mut offers = McpOffers::default();
        for server in servers {
            if server
                .project
                .is_some_and(|project| !trusted_projects.contains(&project))
            {
                continue;
            }
            if a206_mcp::server_callable(&server, &caller).is_err()
                || ceiling.is_some_and(|ceiling| !server.capabilities.is_subset(ceiling))
            {
                continue;
            }
            let session = match self.ensure_session(&server.name).await {
                Ok(Discovered::Session(session)) => session,
                Ok(Discovered::Stopped) => continue,
                Ok(Discovered::Failed(report)) => {
                    offers.unavailable.push((server.name.clone(), report));
                    continue;
                }
                Err(error) => {
                    let report = crate::error::handle("connect_mcp_server", &error);
                    offers.unavailable.push((server.name.clone(), report));
                    continue;
                }
            };
            offers.tools.extend(
                session
                    .current_tools()
                    .iter()
                    .map(|tool| offer(&server, tool)),
            );
        }
        Ok(offers)
    }

    /// The tools of `server`'s live session under its current entry, without
    /// starting it: the run engine routes a call by these.
    pub(crate) fn connected_offers(&self, server: &str) -> Result<Vec<McpOffer>> {
        let config = self.config(server)?;
        let session = self.session(server)?.ok_or(McpError::NotConnected)?;
        Ok(session
            .current_tools()
            .iter()
            .map(|tool| offer(&config, tool))
            .collect())
    }

    /// Whether `thread` may call `tool` now, under its current grant and the
    /// server's current entry; returns the entry.
    fn authorize(
        &self,
        thread: Id,
        server: &str,
        tool: &str,
        approval: Approval,
    ) -> Result<McpServerConfig> {
        let (caller, config) = {
            let store = self.lock()?;
            let config = store
                .state
                .settings
                .mcp_servers
                .iter()
                .find(|s| s.name == server)
                .cloned()
                .ok_or(GatewayError::NotFound("MCP server is not configured"))?;
            if let Some(project) = config.project {
                check(
                    super::trust::is_project_trusted(&store, project),
                    super::trust::TrustError::Restricted {
                        reason: "project-scoped MCP server is blocked in Workspace Trust Restricted Mode; trust this workspace to use it",
                    },
                )?;
            }
            (store.thread(thread)?.clone(), config)
        };
        a206_mcp::authorize(&config, &caller, tool, approval)?;
        Ok(config)
    }

    /// See [`Gateway::call_mcp_tool`].
    pub(crate) async fn call(
        &self,
        thread: Id,
        server: &str,
        tool: &str,
        arguments: serde_json::Map<String, serde_json::Value>,
        approval: Approval,
    ) -> Result<ToolOutput> {
        // Subscribe first, so no change between the check and the call is missed.
        let mut changes = self.servers.changes.subscribe();
        let config = self.authorize(thread, server, tool, approval)?;
        let session = self.session(server)?.ok_or(McpError::NotConnected)?;
        self.agent_may_spend(thread, &config).await?;
        let timeout = config.timeout_seconds.map(Duration::from_secs);
        let revoked = async {
            while changes.changed().await.is_ok() {
                // The running call has the authority of the entry it started
                // under; any change to that entry revokes it.
                let current = self
                    .authorize(thread, server, tool, approval)
                    .and_then(|now| check(now == config, GatewayError::Mcp(McpError::Revoked)));
                if let Err(error) = current {
                    tracing::info!(
                        error = &error as &dyn std::error::Error,
                        %thread,
                        server,
                        tool,
                        "cancelling MCP call"
                    );
                    return;
                }
            }
            // The gateway is gone; its sessions end with it.
            std::future::pending().await
        };
        match session.call_until(tool, arguments, timeout, revoked).await {
            Err(McpError::Service(
                error
                @ (rmcp::ServiceError::TransportClosed | rmcp::ServiceError::TransportSend(_)),
            )) => {
                // The session is gone: the server exited or its pipe broke,
                // unless the gateway stopped or replaced it meanwhile.
                let error = GatewayError::from(McpError::Service(error));
                session_ended(
                    &Arc::downgrade(&self.servers),
                    &self.store,
                    server,
                    &Arc::downgrade(&session),
                    crate::error::report(&error),
                )?;
                Err(error)
            }
            result => Ok(result?),
        }
    }

    /// An agent's call to a remote server spends the server's credential, so
    /// the vault must let that agent use it, as it would a credential the
    /// agent spent itself (AUTH-081, AUTH-082). The session holds the
    /// credential's use; the broker checks and records each agent's call.
    async fn agent_may_spend(&self, thread: Id, config: &McpServerConfig) -> Result<()> {
        let Some((url, credential)) = config
            .http
            .as_ref()
            .and_then(|http| Some((&http.url, http.credential.clone()?)))
        else {
            return Ok(());
        };
        let (on_behalf, root) = {
            let store = self.lock()?;
            (super::run::use_for(&store, thread)?, store.root.clone())
        };
        let Some(on_behalf) = on_behalf else {
            return Ok(());
        };
        let destination = url::Url::parse(url)
            .map_err(|_| McpError::RemoteUrl)?
            .origin()
            .ascii_serialization();
        let pairing = self
            .pairing
            .lock()
            .map_err(poisoned("pairing"))?
            .as_ref()
            .map(|paired| paired.pairing.clone());
        remote::agent_use(&root, pairing, credential, destination, on_behalf).await
    }

    /// The server's live session. A session that ended is dropped here too,
    /// in case its watcher has not run yet.
    fn session(&self, name: &str) -> Result<Option<Arc<Session>>> {
        let session = self
            .servers
            .sessions
            .lock()
            .map_err(poisoned("MCP sessions"))?
            .get(name)
            .cloned();
        match session {
            Some(session) if session.is_closed() => {
                session_ended(
                    &Arc::downgrade(&self.servers),
                    &self.store,
                    name,
                    &Arc::downgrade(&session),
                    crate::error::report(&GatewayError::from(McpError::Exited)),
                )?;
                Ok(None)
            }
            session => Ok(session),
        }
    }
}

fn offer(server: &McpServerConfig, tool: &McpToolInfo) -> McpOffer {
    McpOffer {
        server: server.name.clone(),
        tool: tool.clone(),
        policy: server.policy(&tool.name),
        capabilities: server.capabilities.clone(),
    }
}

fn set_status(
    store: &Mutex<Store>,
    name: &str,
    update: impl FnOnce(&mut McpServerStatus),
) -> Result<()> {
    update_status(&mut *store.lock().map_err(poisoned("state"))?, name, update)
}

fn update_status(
    store: &mut Store,
    name: &str,
    update: impl FnOnce(&mut McpServerStatus),
) -> Result<()> {
    let Some(status) = store.state.mcp_servers.iter_mut().find(|s| s.name == name) else {
        return Err(GatewayError::NotFound("MCP server is not configured"));
    };
    update(status);
    store.persist(Some(EventKind::McpServerChanged { name: name.into() }))?;
    Ok(())
}

/// Forget `session` and mark its server failed with `failure`, unless the
/// gateway already stopped or replaced it.
fn session_ended(
    servers: &Weak<McpServers>,
    store: &Mutex<Store>,
    name: &str,
    session: &Weak<Session>,
    failure: ErrorReport,
) -> Result<()> {
    let Some(servers) = servers.upgrade() else {
        return Ok(());
    };
    // The state lock first, as in `register`, so a replacement session
    // cannot be recorded between this removal and the status written for it.
    let mut store = store.lock().map_err(poisoned("state"))?;
    {
        let mut sessions = servers.sessions.lock().map_err(poisoned("MCP sessions"))?;
        match sessions.get(name) {
            Some(current) if std::ptr::eq(Arc::as_ptr(current), session.as_ptr()) => {
                sessions.remove(name);
            }
            _ => return Ok(()),
        }
    }
    update_status(&mut store, name, |status| {
        status.state = McpServerState::Failed;
        status.failure = Some(failure);
    })
    .ignore_missing()
}

trait IgnoreMissing {
    /// A server removed from settings meanwhile has no status left to update.
    fn ignore_missing(self) -> Result<()>;
}
impl IgnoreMissing for Result<()> {
    fn ignore_missing(self) -> Result<()> {
        match self {
            Err(GatewayError::NotFound(_)) => Ok(()),
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_protocol::Request;

    fn entry(root: &std::path::Path) -> McpServerConfig {
        let executable = root.join("server");
        std::fs::write(&executable, b"").unwrap();
        McpServerConfig {
            name: "tools".into(),
            enabled: false,
            executable: executable.to_str().unwrap().into(),
            runtime_root: root.to_str().unwrap().into(),
            http: None,
            args: vec![],
            env: Default::default(),
            capabilities: Default::default(),
            project: None,
            default_policy: ToolPolicy::Ask,
            tools: Default::default(),
            timeout_seconds: None,
            program_directories: false,
        }
    }
    async fn send(g: &Gateway, body: Command) -> Reply {
        g.request(Request {
            id: Id::new_v4(),
            body,
        })
        .await
        .body
    }
    fn kind(reply: Reply) -> ErrorKind {
        match reply {
            Reply::Error(report) => report.kind,
            other => panic!("expected a failure, got {other:?}"),
        }
    }
    async fn save(g: &Gateway, servers: Vec<McpServerConfig>) -> Reply {
        let mut settings = g.snapshot().unwrap().settings;
        settings.mcp_servers = servers;
        send(g, Command::SaveSettings(Box::new(settings))).await
    }

    #[tokio::test]
    async fn entries_are_validated_and_disabled_servers_never_start() {
        let state = tempfile::tempdir().unwrap();
        let install = tempfile::tempdir().unwrap();
        let g = Gateway::open(state.path()).unwrap();
        let mut bad = entry(install.path());
        bad.name = "Bad_Name".into();
        assert_eq!(kind(save(&g, vec![bad]).await), ErrorKind::InvalidRequest);
        let mut unbound = entry(install.path());
        unbound.capabilities = [Capability::ReadWorkspace].into();
        unbound.project = Some(Id::new_v4());
        assert_eq!(
            kind(save(&g, vec![unbound]).await),
            ErrorKind::InvalidRequest
        );

        assert_eq!(save(&g, vec![entry(install.path())]).await, Reply::Ok);
        let status = &g.snapshot().unwrap().mcp_servers;
        assert_eq!(status.len(), 1);
        assert_eq!(status[0].state, McpServerState::Disconnected);
        let connect = |name: &str| Command::ConnectMcpServer { name: name.into() };
        assert_eq!(
            kind(send(&g, connect("tools")).await),
            ErrorKind::PermissionDenied
        );
        assert_eq!(kind(send(&g, connect("other")).await), ErrorKind::NotFound);
        assert_eq!(g.snapshot().unwrap().mcp_servers[0].failure, None);
    }

    /// Fails before any sandbox starts, so it runs on every platform; this
    /// test binary cannot serve as the Linux sandbox helper.
    #[tokio::test]
    async fn a_server_that_cannot_start_fails_visibly() {
        let state = tempfile::tempdir().unwrap();
        let install = tempfile::tempdir().unwrap();
        let g = Gateway::open(state.path()).unwrap();
        let mut server = entry(install.path());
        server.enabled = true;
        assert_eq!(save(&g, vec![server.clone()]).await, Reply::Ok);
        std::fs::remove_file(&server.executable).unwrap();
        let reply = send(
            &g,
            Command::ConnectMcpServer {
                name: "tools".into(),
            },
        )
        .await;
        assert_eq!(kind(reply), ErrorKind::NotFound);
        let status = g.snapshot().unwrap().mcp_servers.remove(0);
        assert_eq!(status.state, McpServerState::Failed);
        assert_eq!(status.failure.unwrap().kind, ErrorKind::NotFound);

        // A restarted gateway reports no session from before.
        drop(g);
        let g = Gateway::open(state.path()).unwrap();
        let status = g.snapshot().unwrap().mcp_servers.remove(0);
        assert_eq!(status.state, McpServerState::Disconnected);
    }

    /// Like the test above, this fails before any sandbox starts.
    #[tokio::test]
    async fn program_directories_are_checked_again_when_a_server_starts() {
        let state = tempfile::tempdir().unwrap();
        let install = tempfile::tempdir().unwrap();
        let tools = tempfile::tempdir().unwrap();
        let g = Gateway::open(state.path()).unwrap();
        let mut settings = g.snapshot().unwrap().settings;
        settings.program_directories = vec![tools.path().to_owned()];
        let mut server = entry(install.path());
        (server.enabled, server.program_directories) = (true, true);
        settings.mcp_servers = vec![server];
        let saved = send(&g, Command::SaveSettings(Box::new(settings))).await;
        assert_eq!(saved, Reply::Ok);
        drop(tools);
        let connect = Command::ConnectMcpServer {
            name: "tools".into(),
        };
        let Reply::Error(report) = send(&g, connect).await else {
            panic!("a server given a missing directory must not start")
        };
        let status = g.snapshot().unwrap().mcp_servers.remove(0);
        assert_eq!(status.state, McpServerState::Failed);
        let failure = status.failure.unwrap();
        assert_eq!(
            (failure.kind, &failure.message),
            (report.kind, &report.message)
        );
        assert!(failure.message.contains("program directory"), "{failure:?}");
    }

    #[tokio::test]
    async fn changing_program_directories_stops_only_servers_given_them() {
        let state = tempfile::tempdir().unwrap();
        let install = tempfile::tempdir().unwrap();
        let tools = tempfile::tempdir().unwrap();
        let g = Gateway::open(state.path()).unwrap();
        let mut given = entry(install.path());
        (given.enabled, given.program_directories) = (true, true);
        let mut other = entry(install.path());
        (other.name, other.enabled) = ("other".into(), true);
        assert_eq!(save(&g, vec![given, other]).await, Reply::Ok);
        let mut closes = vec![];
        for name in ["tools", "other"] {
            let (session, _, close) = fake_session().await;
            g.attach_mcp_session(name, session).unwrap();
            closes.push(close);
        }
        let live = |name| g.mcp_client().session(name).unwrap().is_some();
        // A save that leaves the directories as they were stops nothing.
        let settings = g.snapshot().unwrap().settings;
        let resaved = send(&g, Command::SaveSettings(Box::new(settings.clone()))).await;
        assert_eq!(resaved, Reply::Ok);
        assert!(live("tools") && live("other"));
        let mut settings = g.snapshot().unwrap().settings;
        settings.program_directories = vec![tools.path().to_owned()];
        let saved = send(&g, Command::SaveSettings(Box::new(settings))).await;
        assert_eq!(saved, Reply::Ok);
        assert!(!live("tools"), "its mounts no longer match the settings");
        assert!(live("other"));
        let state = |name: &str| {
            let statuses = g.snapshot().unwrap().mcp_servers;
            statuses.into_iter().find(|s| s.name == name).unwrap().state
        };
        assert_eq!(state("tools"), McpServerState::Disconnected);
        assert_eq!(state("other"), McpServerState::Connected);
    }

    /// A start that read the directories before a save changed them holds the
    /// old mounts; its session is refused rather than registered.
    #[tokio::test]
    async fn a_server_started_with_directories_since_removed_is_refused() {
        let state = tempfile::tempdir().unwrap();
        let install = tempfile::tempdir().unwrap();
        let tools = tempfile::tempdir().unwrap();
        let g = Gateway::open(state.path()).unwrap();
        let mut server = entry(install.path());
        (server.enabled, server.program_directories) = (true, true);
        let mut settings = g.snapshot().unwrap().settings;
        settings.program_directories = vec![tools.path().to_owned()];
        settings.mcp_servers = vec![server.clone()];
        let saved = send(&g, Command::SaveSettings(Box::new(settings))).await;
        assert_eq!(saved, Reply::Ok);
        let started_with = g.snapshot().unwrap().settings.program_directories;
        let mut settings = g.snapshot().unwrap().settings;
        settings.program_directories = vec![];
        let saved = send(&g, Command::SaveSettings(Box::new(settings))).await;
        assert_eq!(saved, Reply::Ok);

        let (session, _, _close) = fake_session().await;
        let client = g.mcp_client();
        let launch = Launch {
            config: server,
            programs: started_with,
        };
        let registered = client.register("tools", &launch, session);
        assert!(
            matches!(registered, Err(GatewayError::Conflict(_))),
            "{registered:?}"
        );
        assert!(client.session("tools").unwrap().is_none());
        let status = g.snapshot().unwrap().mcp_servers.remove(0);
        assert_eq!(status.state, McpServerState::Disconnected);
    }

    /// A start that fails after a save changed the directories it was given
    /// does not leave callers waiting on it with that failure: they start
    /// the server again with the current directories.
    #[tokio::test]
    async fn callers_waiting_on_a_start_retry_after_its_directories_change() {
        let state = tempfile::tempdir().unwrap();
        let install = tempfile::tempdir().unwrap();
        let tools = tempfile::tempdir().unwrap();
        let g = Gateway::open(state.path()).unwrap();
        let mut server = entry(install.path());
        (server.enabled, server.program_directories) = (true, true);
        assert_eq!(save(&g, vec![server.clone()]).await, Reply::Ok);
        let client = g.mcp_client();
        let Claim::Start(claim) = client.servers.claim("tools").unwrap() else {
            panic!("nothing else is starting the server");
        };
        let waiter = g.mcp_client();
        let waiting = tokio::spawn(async move {
            match waiter.ensure_session("tools").await {
                Ok(Discovered::Failed(report)) => Ok(Some(report)),
                Ok(_) => Ok(None),
                Err(error) => Err(crate::error::report(&error)),
            }
        });
        // The waiter runs until it waits on the claim.
        tokio::task::yield_now().await;
        let mut settings = g.snapshot().unwrap().settings;
        settings.program_directories = vec![tools.path().to_owned()];
        let saved = send(&g, Command::SaveSettings(Box::new(settings))).await;
        assert_eq!(saved, Reply::Ok);
        // The new start fails visibly, so the waiter's outcome is its own.
        std::fs::remove_file(&server.executable).unwrap();
        let stale = crate::error::report(&GatewayError::Conflict("the earlier start failed"));
        claim.outcome.send_replace(Some(stale.clone()));
        drop(claim);
        let outcome = waiting.await.unwrap();
        assert_ne!(
            outcome,
            Ok(Some(stale)),
            "it reported the stale start's failure"
        );
        assert_eq!(outcome.unwrap_err().kind, ErrorKind::NotFound);
    }

    #[test]
    fn a_launch_is_current_only_while_its_entry_and_directories_are() {
        let state = tempfile::tempdir().unwrap();
        let install = tempfile::tempdir().unwrap();
        let mut store = Store::open(state.path()).unwrap();
        let mut given = entry(install.path());
        given.program_directories = true;
        let mut other = entry(install.path());
        other.name = "other".into();
        store.state.settings.mcp_servers = vec![given.clone(), other.clone()];
        let launch = |config: &McpServerConfig, programs: Vec<PathBuf>| Launch {
            config: config.clone(),
            programs,
        };
        assert!(launch(&given, vec![]).current(&store, "tools"));
        let directories = vec![install.path().to_owned()];
        store.state.settings.program_directories = directories.clone();
        assert!(!launch(&given, vec![]).current(&store, "tools"));
        assert!(launch(&given, directories).current(&store, "tools"));
        // An entry that does not opt in is given none, whatever the list.
        assert!(launch(&other, vec![]).current(&store, "other"));
        let mut edited = other.clone();
        edited.timeout_seconds = Some(1);
        assert!(!launch(&edited, vec![]).current(&store, "other"));
        assert!(!launch(&given, vec![]).current(&store, "missing"));
    }

    #[tokio::test]
    async fn calls_and_offers_follow_the_threads_grant() {
        let state = tempfile::tempdir().unwrap();
        let install = tempfile::tempdir().unwrap();
        let g = Gateway::open(state.path()).unwrap();
        let tool = Id::new_v4().to_string();
        let mut server = entry(install.path());
        server.enabled = true;
        server.capabilities = [Capability::Network].into();
        assert_eq!(save(&g, vec![server.clone()]).await, Reply::Ok);
        let Reply::Thread(thread) = send(
            &g,
            Command::CreateThread {
                title: "Research".into(),
                mode: Mode::Research,
            },
        )
        .await
        else {
            panic!("thread created");
        };
        // Revoke default Network grant first to verify MCP calls obey thread grants.
        g.lock()
            .unwrap()
            .thread_mut(thread.id)
            .unwrap()
            .grant
            .capabilities
            .clear();
        let call =
            |approval| g.call_mcp_tool(thread.id, "tools", &tool, Default::default(), approval);
        assert!(matches!(
            call(Approval::Approved).await,
            Err(GatewayError::Mcp(McpError::Denied {
                capability: Capability::Network
            }))
        ));
        // Without the server's authority, nothing is offered and nothing starts.
        assert_eq!(g.mcp_offers(thread.id).await.unwrap(), McpOffers::default());
        assert_eq!(
            g.snapshot().unwrap().mcp_servers[0].state,
            McpServerState::Disconnected
        );

        g.lock()
            .unwrap()
            .thread_mut(thread.id)
            .unwrap()
            .grant
            .capabilities = [Capability::Network].into();
        assert!(matches!(
            call(Approval::NotRequested).await,
            Err(GatewayError::Mcp(McpError::ApprovalRequired))
        ));
        assert!(matches!(
            call(Approval::Approved).await,
            Err(GatewayError::Mcp(McpError::NotConnected))
        ));
        server.tools.insert(tool.clone(), ToolPolicy::Deny);
        assert_eq!(save(&g, vec![server]).await, Reply::Ok);
        assert!(matches!(
            call(Approval::Approved).await,
            Err(GatewayError::Mcp(McpError::ToolDenied))
        ));
    }

    /// A minimal in-memory MCP server offering one tool, `wait`, that never
    /// answers. Cancellations it receives are forwarded; dropping `close`
    /// ends the connection as if the server exited.
    async fn fake_session() -> (
        Session,
        tokio::sync::mpsc::UnboundedReceiver<serde_json::Value>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let (client, server) = tokio::io::duplex(1 << 16);
        let (cancelled_tx, cancelled) = tokio::sync::mpsc::unbounded_channel();
        let (close, closed) = tokio::sync::oneshot::channel::<()>();
        // Ends when the test drops `close` or the client hangs up.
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
                            "serverInfo": { "name": "fake", "version": "1" },
                        }),
                        Some("tools/list") => serde_json::json!({
                            "tools": [{ "name": "wait", "inputSchema": { "type": "object" } }],
                        }),
                        Some("notifications/cancelled") => {
                            cancelled_tx.send(message["params"].clone()).unwrap();
                            continue;
                        }
                        _ => continue,
                    };
                    let reply = serde_json::json!({
                        "jsonrpc": "2.0", "id": message["id"], "result": result,
                    });
                    write
                        .write_all(format!("{reply}\n").as_bytes())
                        .await
                        .unwrap();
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

    /// A gateway with an enabled `tools` server connected to [`fake_session`]
    /// and a thread allowed to call its `wait` tool.
    async fn connected() -> (
        tempfile::TempDir,
        tempfile::TempDir,
        Gateway,
        Thread,
        tokio::sync::mpsc::UnboundedReceiver<serde_json::Value>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let state = tempfile::tempdir().unwrap();
        let install = tempfile::tempdir().unwrap();
        let g = Gateway::open(state.path()).unwrap();
        let mut server = entry(install.path());
        server.enabled = true;
        server.capabilities = [Capability::Network].into();
        server.default_policy = ToolPolicy::Allow;
        assert_eq!(save(&g, vec![server]).await, Reply::Ok);
        let Reply::Thread(thread) = send(
            &g,
            Command::CreateThread {
                title: "Research".into(),
                mode: Mode::Research,
            },
        )
        .await
        else {
            panic!("thread created");
        };
        // Revoke default Network grant first to verify MCP calls obey thread grants.
        g.lock()
            .unwrap()
            .thread_mut(thread.id)
            .unwrap()
            .grant
            .capabilities
            .clear();
        g.lock()
            .unwrap()
            .thread_mut(thread.id)
            .unwrap()
            .grant
            .capabilities = [Capability::Network].into();
        let (session, cancelled, close) = fake_session().await;
        g.attach_mcp_session("tools", session).unwrap();
        (state, install, g, *thread, cancelled, close)
    }

    #[tokio::test]
    async fn revoking_a_grant_cancels_a_running_call() {
        let (_state, _install, g, thread, mut cancelled, _close) = connected().await;
        let call = g.call_mcp_tool(
            thread.id,
            "tools",
            "wait",
            Default::default(),
            Approval::NotRequested,
        );
        let revoke = async {
            // Unrelated changes leave the call running.
            let renamed = send(
                &g,
                Command::RenameThread {
                    id: thread.id,
                    title: "Renamed".into(),
                },
            )
            .await;
            assert!(!matches!(renamed, Reply::Error(_)), "{renamed:?}");
            // Chat mode cannot hold Network, so the thread loses it.
            send(
                &g,
                Command::ConfigureThread {
                    id: thread.id,
                    mode: Mode::Chat,
                    model: None,
                    subagent_models: Default::default(),
                },
            )
            .await
        };
        let (result, configured) = tokio::join!(call, revoke);
        assert!(matches!(configured, Reply::Thread(_)), "{configured:?}");
        assert!(matches!(result, Err(GatewayError::Mcp(McpError::Revoked))));
        // The server is told to stop, and its session stays up for others.
        let notice = cancelled.recv().await.unwrap();
        assert_eq!(notice["reason"], McpError::Revoked.to_string());
        assert_eq!(
            g.snapshot().unwrap().mcp_servers[0].state,
            McpServerState::Connected
        );
    }

    #[tokio::test]
    async fn a_server_that_exits_is_marked_failed() {
        let (_state, _install, g, thread, _cancelled, close) = connected().await;
        let session = g.mcp.session("tools").unwrap().unwrap();
        drop(close);
        session.closed().await;
        drop(session);
        // Offers do not use the dead session, whether or not its watcher ran.
        let offers = g.mcp_offers(thread.id).await.unwrap();
        assert!(offers.tools.is_empty());
        assert!(g.mcp.servers.sessions.lock().unwrap().is_empty());
        let status = g.snapshot().unwrap().mcp_servers.remove(0);
        assert_eq!(status.state, McpServerState::Failed);
        assert!(status.failure.is_some());
    }

    #[tokio::test]
    async fn concurrent_discovery_shares_one_start() {
        let state = tempfile::tempdir().unwrap();
        let install = tempfile::tempdir().unwrap();
        let g = Gateway::open(state.path()).unwrap();
        let mut server = entry(install.path());
        server.enabled = true;
        assert_eq!(save(&g, vec![server]).await, Reply::Ok);
        let Reply::Thread(thread) = send(
            &g,
            Command::CreateThread {
                title: "Chat".into(),
                mode: Mode::Chat,
            },
        )
        .await
        else {
            panic!("thread created");
        };
        // Hold a start open so both callers must wait for it, then fail it.
        let Claim::Start(claim) = g.mcp.servers.claim("tools").unwrap() else {
            panic!("nothing else is starting");
        };
        let failure = crate::error::report(&GatewayError::from(McpError::Unsupported))
            .with_correlation(Id::new_v4());
        let release = async {
            tokio::task::yield_now().await;
            claim.outcome.send_replace(Some(failure.clone()));
            drop(claim);
        };
        let (first, second, ()) =
            tokio::join!(g.mcp_offers(thread.id), g.mcp_offers(thread.id), release);
        // Both callers report that start's failure; neither starts the server again.
        for offers in [first.unwrap(), second.unwrap()] {
            assert_eq!(offers.unavailable, [("tools".to_owned(), failure.clone())]);
        }
        assert_eq!(
            g.snapshot().unwrap().mcp_servers[0].state,
            McpServerState::Disconnected
        );

        // A start cut short by a disconnect leaves the server out, not failed.
        let Claim::Start(claim) = g.mcp.servers.claim("tools").unwrap() else {
            panic!("nothing else is starting");
        };
        let disconnect = async {
            tokio::task::yield_now().await;
            g.disconnect_mcp("tools").unwrap();
            claim.outcome.send_replace(Some(failure.clone()));
            drop(claim);
        };
        let (offers, ()) = tokio::join!(g.mcp_offers(thread.id), disconnect);
        assert_eq!(offers.unwrap(), McpOffers::default());
    }
}
