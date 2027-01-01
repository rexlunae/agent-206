//! SQLite WAL snapshot, event journal and durable request deduplication.
use crate::messengers::SavedCursor;
use crate::provider::now;
use a206_core::{schedule::MAX_JOB_RUNS, *};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::{Path, PathBuf};

pub(crate) mod day_tokens;
mod graphs;
mod peers;
pub(crate) mod threads;
mod tickets;
/// A ticket for tests outside the store.
#[cfg(test)]
pub(crate) use tickets::tests::ticket as test_ticket;
mod triggers;
pub(crate) mod watchers;
pub use threads::ReplayResult;
pub use tickets::{HandedOut, Stored as StoredTicket, TicketWrite, Wake};
pub use triggers::{Fired, QueuedChange, TriggerWrite};

/// Why durable gateway state could not be opened, read or written.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("could not prepare the data directory")]
    Directory(#[source] std::io::Error),
    #[error("a gateway already owns this data directory")]
    Owned(#[source] std::io::Error),
    #[error("state database failed")]
    Database(#[from] rusqlite::Error),
    #[error("stored state is unreadable")]
    Decode(#[from] rmp_serde::decode::Error),
    #[error("state could not be encoded")]
    Encode(#[from] rmp_serde::encode::Error),
    #[error("could not read settings.toml")]
    ReadSettings(#[source] std::io::Error),
    #[error("settings.toml is invalid")]
    Settings(#[source] toml::de::Error),
    #[error("the bundled extensions are invalid")]
    Builtin(#[source] a206_extensions::ManifestError),
    #[error("stored provider presets are invalid")]
    Presets(#[source] crate::provider::PresetError),
    #[error("snapshot capacity reached; paged history is not implemented yet")]
    Full,
    #[error("event cursor unavailable; request a fresh snapshot")]
    Cursor,
    #[error("invalid thread list cursor")]
    InvalidCursor,
    #[error("request id reused with a different command")]
    ReusedId,
    #[error("thread not found")]
    ThreadNotFound,
    #[error(
        "the state database does not open with this key: it is sealed with another, or not sealed"
    )]
    Sealed(#[source] rusqlite::Error),
    #[error("a store key must be 64 hexadecimal digits")]
    StoreKey,
    #[error("this data directory belongs to a sealed environment; unlock the environment instead")]
    Environment,
}
impl crate::error::Classified for StoreError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(match self {
            Self::Owned(_) | Self::ReusedId | Self::Cursor => ErrorKind::Conflict,
            Self::Settings(_) | Self::Presets(_) | Self::InvalidCursor => ErrorKind::InvalidRequest,
            Self::Encode(_) | Self::Builtin(_) => ErrorKind::Internal,
            Self::ThreadNotFound => ErrorKind::NotFound,
            Self::Sealed(_) | Self::Environment => ErrorKind::PermissionDenied,
            Self::StoreKey => ErrorKind::InvalidRequest,
            Self::Directory(_)
            | Self::Database(_)
            | Self::Decode(_)
            | Self::ReadSettings(_)
            | Self::Full => ErrorKind::Storage,
        })
    }
}
type Result<T, E = StoreError> = std::result::Result<T, E>;
/// Largest snapshot kept: one frame, less room for the envelope it travels in.
const LIMIT: usize = a206_protocol::MAX_FRAME - 65_536;
/// Format version of a saved messenger position.
const CURSOR_VERSION: u32 = 1;

#[derive(serde::Serialize, serde::Deserialize)]
struct StoredCursor {
    version: u32,
    cursor: SavedCursor,
}

/// Open the single profile lock used by both startup and offline stop intent.
pub(crate) fn profile_lock(root: &Path) -> std::io::Result<std::fs::File> {
    lock_file(root, "gateway.lock")
}
/// Internal fixed lock filenames only; these never come from a command or plugin.
pub(crate) fn lock_file(root: &Path, name: &str) -> std::io::Result<std::fs::File> {
    std::fs::create_dir_all(root)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join(name))
}
/// An exclusive lock on one of the profile's lock files, released when
/// dropped. A child that another thread is starting holds a copy of every
/// descriptor until it execs, and the lock belongs to the open file rather
/// than to one descriptor, so closing ours alone would leave the lock held
/// by that copy. Dropping unlocks first, which releases it for every copy.
pub(crate) struct Held(std::fs::File);
impl Held {
    /// Take the lock on `file`, or `WouldBlock` while another holder has it.
    pub(crate) fn try_lock(file: std::fs::File) -> std::io::Result<Self> {
        fs2::FileExt::try_lock_exclusive(&file)?;
        Ok(Self(file))
    }
}
impl Drop for Held {
    fn drop(&mut self) {
        if let Err(error) = fs2::FileExt::unlock(&self.0) {
            // Closing the descriptor still releases it once no copy remains.
            tracing::warn!(
                error = &error as &dyn std::error::Error,
                "could not release a profile lock"
            );
        }
    }
}
pub struct Store {
    db: Connection,
    pub state: Snapshot,
    pub root: PathBuf,
    /// Seals the files a sealed environment keeps beside its database;
    /// `None` in an ordinary profile.
    pub sealer: Option<std::sync::Arc<crate::sealed::Sealer>>,
    /// The providers last written to [`a206_broker::SHARED_PROVIDERS_FILE`].
    exported: Option<Vec<ProviderConfig>>,
    /// Cached encoded [`ThreadSummary`] bytes currently indexed in SQLite
    /// `thread_index`, so each persist only writes changed or removed threads.
    indexed_threads: std::collections::BTreeMap<Id, Vec<u8>>,
    /// Broadcast channel for committed journal events (GW-008). Events are
    /// sent strictly after `tx.commit()?` succeeds.
    events_tx: tokio::sync::broadcast::Sender<Event>,
    // Last, so the database is closed before another owner may open it.
    _lock: Held,
}
/// Cancel every call a restart left unfinished, a graph run's steps
/// (GRF-026) included.
fn interrupted_calls(calls: &mut [a206_core::ToolCall]) {
    for call in calls {
        interrupted_calls(&mut call.steps);
        if !call.state.is_final() {
            let report = a206_core::ErrorReport::new(
                a206_core::ErrorKind::Unavailable,
                "The gateway restarted before this tool call finished.",
            );
            call.state = a206_core::ToolCallState::Cancelled;
            call.output = Some(report.detail());
            call.error = Some(report);
        }
    }
}

/// The key a sealed environment's state is encrypted with (ENV-003,
/// ENV-006): 256 bits as 64 hex digits, from its own vault. Held only in
/// memory and zeroized when dropped.
pub struct StoreKey(zeroize::Zeroizing<String>);
impl StoreKey {
    pub fn new(hex: String) -> Result<Self> {
        let hex = zeroize::Zeroizing::new(hex);
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(StoreError::StoreKey);
        }
        Ok(Self(hex))
    }
}
impl std::fmt::Debug for StoreKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StoreKey([REDACTED])")
    }
}

/// Open the state database, keyed with SQLCipher when sealed. SQLCipher
/// encrypts every page, the write-ahead log and journals with AES-256 and
/// authenticates each page with HMAC-SHA512; temporary tables stay in
/// memory, so nothing of a sealed environment reaches disk in the clear.
fn open_database(root: &Path, key: Option<&StoreKey>) -> Result<Connection> {
    let db = Connection::open(root.join("state.sqlite3"))?;
    if let Some(key) = key {
        // SQLCipher would print decryption failures to stderr; the failure
        // reaches the caller as `StoreError::Sealed` instead.
        db.execute_batch("PRAGMA cipher_log_level = NONE;")?;
        // A raw key, not a passphrase: it is already 256 random bits.
        let pragma = zeroize::Zeroizing::new(format!("PRAGMA key = \"x'{}'\";", key.0.as_str()));
        db.execute_batch(&pragma)?;
        db.execute_batch("PRAGMA temp_store=MEMORY;")?;
    }
    // The first read checks the key: a wrong key, a sealed database opened
    // without one, or a plain one opened with one, fails here.
    db.query_row("SELECT count(*) FROM sqlite_master", [], |row| {
        row.get::<_, i64>(0)
    })
    .map_err(|error| match error {
        rusqlite::Error::SqliteFailure(failure, _)
            if failure.code == rusqlite::ErrorCode::NotADatabase =>
        {
            StoreError::Sealed(error)
        }
        error => StoreError::Database(error),
    })?;
    Ok(db)
}

impl Store {
    pub fn open(root: &Path) -> Result<Self> {
        Self::open_with(root, None)
    }

    /// Open a sealed environment's state with its store key (ENV-003).
    pub fn open_sealed(root: &Path, key: &StoreKey) -> Result<Self> {
        Self::open_with(root, Some(key))
    }

    fn open_with(root: &Path, key: Option<&StoreKey>) -> Result<Self> {
        crate::error::check(
            key.is_some() || !root.join(a206_broker::ENVIRONMENT_MARKER).exists(),
            StoreError::Environment,
        )?;
        let lock = Held::try_lock(profile_lock(root).map_err(StoreError::Directory)?)
            .map_err(StoreError::Owned)?;
        let db = open_database(root, key)?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
            CREATE TABLE IF NOT EXISTS snapshot(id INTEGER PRIMARY KEY CHECK(id=1), payload BLOB NOT NULL);
            CREATE TABLE IF NOT EXISTS events(seq INTEGER PRIMARY KEY AUTOINCREMENT, payload BLOB NOT NULL);
            CREATE TABLE IF NOT EXISTS requests(id TEXT PRIMARY KEY, request BLOB NOT NULL, reply BLOB);
            CREATE TABLE IF NOT EXISTS extension_state(extension TEXT NOT NULL, key TEXT NOT NULL, value BLOB NOT NULL, PRIMARY KEY(extension, key));
            CREATE TABLE IF NOT EXISTS messenger_cursors(messenger TEXT PRIMARY KEY, payload BLOB NOT NULL);
            CREATE TABLE IF NOT EXISTS job_runs(seq INTEGER PRIMARY KEY AUTOINCREMENT, job TEXT NOT NULL, run TEXT NOT NULL UNIQUE, payload BLOB NOT NULL);
            CREATE INDEX IF NOT EXISTS job_runs_by_job ON job_runs(job, seq);
            CREATE TABLE IF NOT EXISTS download_staging(id TEXT PRIMARY KEY, path TEXT NOT NULL);")?;
        db.execute_batch(tickets::SCHEMA)?;
        db.execute_batch(day_tokens::SCHEMA)?;
        db.execute_batch(peers::SCHEMA)?;
        db.execute_batch(triggers::SCHEMA)?;
        triggers::migrate(&db)?;
        triggers::unrecorded(&db)?;
        db.execute_batch(watchers::SCHEMA)?;
        watchers::unrecorded(&db)?;
        db.execute_batch(graphs::SCHEMA)?;
        graphs::interrupted(&db)?;
        db.execute_batch(threads::SCHEMA)?;
        let data: Option<Vec<u8>> = db
            .query_row("SELECT payload FROM snapshot WHERE id=1", [], |row| {
                row.get(0)
            })
            .optional()?;
        let state = if let Some(data) = data {
            rmp_serde::from_slice(&data)?
        } else {
            // A sealed store never reads settings left in the clear.
            let settings = if key.is_none() && root.join("settings.toml").exists() {
                toml::from_str(
                    &std::fs::read_to_string(root.join("settings.toml"))
                        .map_err(StoreError::ReadSettings)?,
                )
                .map_err(StoreError::Settings)?
            } else {
                Settings::default()
            };
            Snapshot {
                settings,
                threads: vec![],
                projects: vec![],
                catalogs: vec![],
                downloads: vec![],
                plugins: vec![],
                last_event: 0,
                managed_joshua_provider: None,
                joshua_instances: vec![],
                messengers: vec![],
                mcp_servers: vec![],
                jobs: vec![],
                extension_proposals: vec![],
                goals: vec![],
                work_items: vec![],
                staffing: vec![],
                user_tickets: vec![],
            }
        };
        let (events_tx, _) = tokio::sync::broadcast::channel(1024);
        let mut store = Self {
            db,
            state,
            root: root.to_owned(),
            sealer: key
                .map(|key| std::sync::Arc::new(crate::sealed::Sealer::new(key.0.as_bytes()))),
            exported: None,
            indexed_threads: std::collections::BTreeMap::new(),
            events_tx,
            _lock: lock,
        };
        crate::provider::validate_presets(&store.state.settings.provider_presets)
            .map_err(StoreError::Presets)?;
        store.state.plugins = bundled_plugins(&store.state.plugins)?;
        // Settings saved under a tool's old name apply under its new one
        // (RUN-054); the next save stores them so.
        for thread in &mut store.state.threads {
            a206_core::tools::rename_tools(&mut thread.tool_permissions);
            a206_core::tools::rename_tools(&mut thread.agent_tool_permissions);
            // A grant saved before Web existed keeps reading the web (D-24).
            Capability::implied(&mut thread.grant.capabilities);
        }
        for staffing in &mut store.state.staffing {
            a206_core::tools::rename_tools(&mut staffing.tool_permissions);
        }
        // Upgrade unmodified saved ACP preset host lists when bundled vendor
        // endpoints expand (leaving user-customized host lists untouched).
        for backend in &mut store.state.settings.backends {
            if let Some(agent) = &mut backend.agent {
                a206_core::AcpAgentPreset::upgrade_legacy_hosts(agent);
            }
        }
        // A fresh gateway has no owned child. Retire persisted managed connections
        // and reset runtime-only Joshua state without touching user-configured providers.
        store.state.reset_runtime_joshua();
        // A fresh gateway has no MCP sessions: every configured server starts
        // disconnected, and nothing from an earlier session counts as connected.
        store.state.mcp_servers = store
            .state
            .settings
            .mcp_servers
            .iter()
            .map(|server| McpServerStatus {
                name: server.name.clone(),
                ..Default::default()
            })
            .collect();
        // Before interrupted runs are marked failed, which it reads.
        crate::schedule::recover(&mut store.state.jobs, &store.state.threads);
        for thread in &mut store.state.threads {
            // No run survives a restart, so neither do its approvals,
            // questions or calls.
            thread.approvals.clear();
            thread.prompts.clear();
            thread.folder_requests.clear();
            // Messages steered to the interrupted run stay in the
            // conversation, after it.
            let mut steered = std::mem::take(&mut thread.steering);
            thread.messages.append(&mut steered);
            // Nor does a pause, which held a run.
            thread.paused = false;
            thread.held = false;
            // Nor any wait on a model; its timings stay unfinished.
            thread.model_started = None;
            for message in &mut thread.messages {
                interrupted_calls(&mut message.tool_calls);
            }
            // An interrupted compaction is not a run: the previous run's
            // outcome stays.
            if let Some(prior) = thread.compacting.take() {
                thread.state = prior;
            } else if thread.state == RunState::Cancelling {
                // Cancellation was already requested before restart (GW-009).
                thread.state = RunState::Cancelled;
            } else if thread.state == RunState::Running {
                thread.state = RunState::Failed;
                thread.backend_path_failure = None;
                thread.error = Some(a206_core::ErrorReport::new(
                    a206_core::ErrorKind::Unavailable,
                    if thread.stopped_by_lock {
                        "The environment locked while this run was in progress."
                    } else {
                        "The gateway restarted while this run was in progress."
                    },
                ));
            }
        }
        for download in &mut store.state.downloads {
            if matches!(
                download.state,
                DownloadState::Running | DownloadState::Queued | DownloadState::Paused
            ) {
                download.state = DownloadState::Failed;
                download.resumable = false;
                download.peers = None;
                download.fail(a206_core::ErrorReport::new(
                    a206_core::ErrorKind::Cancelled,
                    "Gateway restarted; partial transfer data was cleaned up. Start a new transfer to retry.",
                ));
            }
        }
        store.cleanup_abandoned_download_staging();
        // Recovery settled interrupted runs; their history follows.
        let tx = store.db.transaction()?;
        for job in &store.state.jobs {
            record_run(&tx, &store.state, job.id)?;
        }
        unrecorded(&tx)?;
        let indexed = threads::rebuild(&tx, &store.state.threads)?;
        tx.commit()?;
        store.indexed_threads = indexed;
        store.persist(None)?;
        Ok(store)
    }
    /// Record a non-secret `.part` staging path for an active or paused
    /// download so startup recovery can reclaim abandoned partial files.
    pub fn record_download_staging(&self, id: Id, path: &Path) {
        if let Some(path_str) = path.to_str()
            && let Err(err) = self.db.execute(
                "INSERT OR REPLACE INTO download_staging(id, path) VALUES (?1, ?2)",
                rusqlite::params![id.to_string(), path_str],
            )
        {
            tracing::warn!(%id, error = &err as &dyn std::error::Error, "could not record download staging path");
        }
    }

    /// Remove the recorded staging path for `id` once the transfer finishes or is cancelled.
    pub fn clear_download_staging(&self, id: Id) {
        if let Err(err) = self.db.execute(
            "DELETE FROM download_staging WHERE id = ?1",
            rusqlite::params![id.to_string()],
        ) {
            tracing::warn!(%id, error = &err as &dyn std::error::Error, "could not clear download staging path");
        }
    }

    fn cleanup_abandoned_download_staging(&self) {
        let mut entries = Vec::new();
        if let Ok(mut stmt) = self.db.prepare("SELECT id, path FROM download_staging")
            && let Ok(rows) = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
        {
            for row in rows.flatten() {
                entries.push((row.0, PathBuf::from(row.1)));
            }
        }
        let torrent_root = self.root.join("openface-torrents");
        let canonical_torrent_root = std::fs::canonicalize(&torrent_root).ok();
        for (id, path) in entries {
            let mut clear_row = false;
            match std::fs::symlink_metadata(&path) {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    clear_row = true;
                }
                Err(err) => {
                    tracing::debug!(path = %path.display(), %err, "could not inspect staging path");
                }
                Ok(meta) => {
                    // Only remove explicitly recorded regular `.part` files or explicitly
                    // recorded direct child torrent staging directories; never follow
                    // symlinks or touch unrelated directories.
                    let is_part = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.ends_with(".part"));
                    if is_part && meta.file_type().is_file() {
                        match std::fs::remove_file(&path) {
                            Ok(()) => clear_row = true,
                            Err(err) => {
                                tracing::debug!(path = %path.display(), %err, "could not remove abandoned partial download");
                            }
                        }
                    } else {
                        let is_owned_torrent_dir = meta.file_type().is_dir()
                            && path.parent().is_some_and(|parent| {
                                parent == torrent_root
                                    || canonical_torrent_root.as_ref().is_some_and(|canon| {
                                        std::fs::canonicalize(parent).ok().as_ref() == Some(canon)
                                    })
                            });
                        if is_owned_torrent_dir {
                            match std::fs::remove_dir_all(&path) {
                                Ok(()) => clear_row = true,
                                Err(err) => {
                                    tracing::warn!(
                                        path = %path.display(),
                                        error = &err as &dyn std::error::Error,
                                        "could not remove abandoned torrent staging directory"
                                    );
                                }
                            }
                        } else {
                            // Not a removable staging artifact (e.g. symlink or unexpected path): drop stale tracking.
                            clear_row = true;
                        }
                    }
                }
            }
            if clear_row
                && let Err(err) = self
                    .db
                    .execute("DELETE FROM download_staging WHERE id = ?1", [id])
            {
                tracing::warn!(
                    error = &err as &dyn std::error::Error,
                    "could not clear download_staging row during startup recovery"
                );
            }
        }
    }

    /// Subscribe to live committed journal events (GW-008). Callers holding
    /// the store lock get a race-free cut between SQLite replay and live push.
    pub fn subscribe_events(&self) -> tokio::sync::broadcast::Receiver<Event> {
        self.events_tx.subscribe()
    }
    pub fn persist(&mut self, kind: Option<EventKind>) -> Result<()> {
        self.persist_settling(kind, None)
    }
    /// [`Store::persist`] publishing each of `kinds`, all in one
    /// transaction with a single snapshot write: a change that touches many
    /// records is saved whole or not at all.
    pub fn persist_all(&mut self, kinds: Vec<EventKind>) -> Result<()> {
        self.persist_with(kinds, None, &tickets::Batch::default())
    }
    /// [`Store::persist`], also recording in the same transaction how
    /// `settled`, an earlier run no longer its job's latest, ended.
    pub fn persist_settling(
        &mut self,
        kind: Option<EventKind>,
        settled: Option<&JobRun>,
    ) -> Result<()> {
        self.persist_with(
            kind.into_iter().collect(),
            settled,
            &tickets::Batch::default(),
        )
    }
    /// Persist the snapshot with `kinds` published in order, `settled`
    /// recorded and `tickets` written, all in one transaction.
    fn persist_with(
        &mut self,
        kinds: Vec<EventKind>,
        settled: Option<&JobRun>,
        tickets: &tickets::Batch<'_>,
    ) -> Result<()> {
        self.narrow_listing();
        let result = self.persist_inner(kinds, settled, tickets);
        if result.is_ok() {
            self.export_providers();
        }
        if result.is_err() {
            // Restore the committed snapshot after a rejected or failed mutation.
            let data: Option<Vec<u8>> = self
                .db
                .query_row("SELECT payload FROM snapshot WHERE id=1", [], |row| {
                    row.get(0)
                })
                .optional()?;
            if let Some(data) = data {
                self.state = rmp_serde::from_slice(&data)?;
            }
        }
        result
    }
    /// Write the profile's providers, without secrets, where its vault
    /// broker reads them for sealed environments (ENV-017), whenever they
    /// changed. A sealed store has none to share. A failed write is logged:
    /// the state it follows is already committed, and the next change
    /// writes again.
    fn export_providers(&mut self) {
        if self.sealer.is_some() || self.exported.as_ref() == Some(&self.state.settings.providers) {
            return;
        }
        self.write_listing(self.state.settings.providers.clone());
    }
    /// Before a change commits that removes or changes a listed provider,
    /// narrow the listing to what both the old and new state hold, so no
    /// moment, a crash included, lists more than the committed state.
    fn narrow_listing(&mut self) {
        if self.sealer.is_some() {
            return;
        }
        let Some(old) = &self.exported else {
            return;
        };
        let new = &self.state.settings.providers;
        if old.iter().all(|p| new.contains(p)) {
            return;
        }
        let narrowed = old.iter().filter(|p| new.contains(p)).cloned().collect();
        self.write_listing(narrowed);
    }
    /// Replace the listing with `providers`; on failure remove it, so the
    /// broker lists none rather than an outdated set.
    fn write_listing(&mut self, providers: Vec<ProviderConfig>) {
        #[derive(serde::Serialize)]
        struct Shared<'a> {
            providers: Vec<&'a ProviderConfig>,
        }
        let shared = Shared {
            providers: providers.iter().filter(|p| !p.shared).collect(),
        };
        let written = toml::to_string(&shared)
            .map_err(std::io::Error::other)
            .and_then(|text| {
                let path = self.root.join(a206_broker::SHARED_PROVIDERS_FILE);
                let temporary = path.with_extension("toml.new");
                std::fs::write(&temporary, text)?;
                std::fs::File::open(&temporary)?.sync_all()?;
                std::fs::rename(&temporary, path)
            });
        match written {
            Ok(()) => {
                self.exported = Some(providers);
                // From now on the broker trusts only the listing.
                let marker = self.root.join(a206_broker::SHARED_PROVIDERS_MARKER);
                if !marker.exists()
                    && let Err(error) = std::fs::write(marker, b"")
                {
                    let error: &(dyn std::error::Error + 'static) = &error;
                    tracing::warn!(error, "could not mark the provider listing as written");
                }
            }
            Err(error) => {
                let error: &(dyn std::error::Error + 'static) = &error;
                tracing::warn!(error, "could not write the providers environments may use");
                // An outdated listing must not keep a removed provider
                // usable: once a listing was written, none means none.
                let path = self.root.join(a206_broker::SHARED_PROVIDERS_FILE);
                if let Err(error) = std::fs::remove_file(path)
                    && error.kind() != std::io::ErrorKind::NotFound
                {
                    let error: &(dyn std::error::Error + 'static) = &error;
                    tracing::error!(error, "could not remove the outdated provider listing");
                }
                self.exported = None;
            }
        }
    }
    /// Bytes the snapshot can still grow by before a persist is refused as
    /// [`StoreError::Full`].
    pub fn remaining(&self) -> Result<usize> {
        Ok(LIMIT.saturating_sub(rmp_serde::to_vec_named(&self.state)?.len() + 1))
    }
    fn persist_inner(
        &mut self,
        kinds: Vec<EventKind>,
        settled: Option<&JobRun>,
        tickets: &tickets::Batch<'_>,
    ) -> Result<()> {
        if rmp_serde::to_vec_named(&self.state)?.len() >= LIMIT {
            return Err(StoreError::Full);
        }
        let tx = self.db.transaction()?;
        // Pruned from the history meanwhile, it updates nothing.
        if let Some(run) = settled {
            tx.execute(
                "UPDATE job_runs SET payload=?1 WHERE run=?2",
                params![rmp_serde::to_vec_named(run)?, run.id.to_string()],
            )?;
        }
        tickets::write(&tx, tickets)?;
        let fired = tickets.fired.cloned().unwrap_or_default();
        triggers::write(&tx, &fired.writes)?;
        triggers::note_answered(&tx, fired.answers)?;
        triggers::queue_changes(
            &tx,
            tickets.writes,
            tickets.fired.map(|fired| fired.chain.as_slice()),
        )?;
        watchers::queue_watched(&tx, tickets.writes)?;
        if let Some(change) = &tickets.pairing {
            peers::write(&tx, change)?;
        }
        let mut committed_events = Vec::with_capacity(kinds.len());
        for kind in kinds {
            let job = match kind {
                EventKind::JobChanged { id } => Some(id),
                _ => None,
            };
            let seq = self.state.last_event + 1;
            let event = Event {
                sequence: seq,
                at: now(),
                kind,
            };
            tx.execute(
                "INSERT INTO events(seq,payload) VALUES(?1,?2)",
                params![seq, rmp_serde::to_vec_named(&event)?],
            )?;
            self.state.last_event = seq;
            tx.execute(
                "DELETE FROM events WHERE seq < ?1",
                [seq.saturating_sub(10_000)],
            )?;
            // Every change to a job's latest run publishes this, so its
            // history commits with the snapshot that shows it.
            if let Some(job) = job {
                record_run(&tx, &self.state, job)?;
            }
            committed_events.push(event);
        }
        let indexed = threads::sync(&tx, &self.state.threads, &self.indexed_threads)?;
        tx.execute("INSERT INTO snapshot(id,payload) VALUES(1,?1) ON CONFLICT(id) DO UPDATE SET payload=excluded.payload", [rmp_serde::to_vec_named(&self.state)?])?;
        tx.commit()?;
        self.indexed_threads = indexed;
        for event in committed_events {
            // Zero active subscribers is expected and harmless.
            self.events_tx.send(event).ignore();
        }
        Ok(())
    }
    /// See [`Command::JobRuns`](a206_core::Command::JobRuns).
    pub fn job_runs(&self, job: Id) -> Result<Vec<JobRun>> {
        let mut stmt = self
            .db
            .prepare("SELECT payload FROM job_runs WHERE job=?1 ORDER BY seq DESC LIMIT ?2")?;
        let rows = stmt.query_map(params![job.to_string(), MAX_JOB_RUNS], |row| {
            row.get::<_, Vec<u8>>(0)
        })?;
        rows.map(|r| Ok(rmp_serde::from_slice(&r?)?)).collect()
    }
    pub fn events(&self, after: u64) -> Result<Vec<Event>> {
        if after > self.state.last_event || self.state.last_event.saturating_sub(after) > 10_000 {
            return Err(StoreError::Cursor);
        }
        let mut stmt = self
            .db
            .prepare("SELECT payload FROM events WHERE seq > ?1 ORDER BY seq LIMIT 512")?;
        let rows = stmt.query_map([after], |row| row.get::<_, Vec<u8>>(0))?;
        rows.map(|r| Ok(rmp_serde::from_slice(&r?)?)).collect()
    }
    /// See [`Command::Activity`](a206_core::Command::Activity). Only the
    /// retained journal is read, so the oldest page ends where the journal does.
    pub fn activity(&self, before: Option<u64>, limit: u32) -> Result<ActivityPage> {
        // A page always holds at least one event, so a page that says older
        // activity remains also carries the cursor to reach it.
        let limit = usize::try_from(limit.clamp(1, MAX_ACTIVITY)).unwrap_or(1);
        let before = before.unwrap_or(self.state.last_event.saturating_add(1));
        let mut stmt = self
            .db
            .prepare("SELECT payload FROM events WHERE seq < ?1 ORDER BY seq DESC")?;
        let mut rows = stmt.query([before])?;
        let mut events = Vec::with_capacity(limit);
        let mut more = false;
        while let Some(row) = rows.next()? {
            let event: Event = rmp_serde::from_slice(&row.get::<_, Vec<u8>>(0)?)?;
            if event.kind.is_progress() {
                continue;
            }
            if events.len() == limit {
                more = true;
                break;
            }
            events.push(event);
        }
        Ok(ActivityPage { events, more })
    }
    /// A duplicate pending request is indeterminate, never silently executed a second time.
    pub fn begin(&mut self, id: Id, command: &Command) -> Result<Option<Reply>> {
        let body = rmp_serde::to_vec_named(command)?;
        let previous: Option<(Vec<u8>, Option<Vec<u8>>)> = self
            .db
            .query_row(
                "SELECT request,reply FROM requests WHERE id=?1",
                [id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((request, reply)) = previous {
            if request != body {
                return Err(StoreError::ReusedId);
            }
            return Ok(Some(if let Some(reply) = reply {
                rmp_serde::from_slice(&reply)?
            } else {
                let report = a206_core::ErrorReport::new(
                    a206_core::ErrorKind::Conflict,
                    "request was already accepted; outcome is pending or unknown; refresh state before retrying",
                )
                .with_correlation(id);
                crate::error::record("replay", &report);
                Reply::Error(report)
            }));
        }
        self.db.execute(
            "INSERT INTO requests(id,request) VALUES(?1,?2)",
            params![id.to_string(), body],
        )?;
        Ok(None)
    }
    pub fn finish(&self, id: Id, reply: &Reply) -> Result<()> {
        self.db.execute(
            "UPDATE requests SET reply=?1 WHERE id=?2",
            params![rmp_serde::to_vec_named(reply)?, id.to_string()],
        )?;
        Ok(())
    }
    /// Where messenger `name` last saved its reading position. A position
    /// saved in another format version is not resumed.
    pub fn messenger_cursor(&self, name: &str) -> Result<Option<SavedCursor>> {
        let payload: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT payload FROM messenger_cursors WHERE messenger=?1",
                [name],
                |row| row.get(0),
            )
            .optional()?;
        let Some(payload) = payload else {
            return Ok(None);
        };
        let saved: StoredCursor = rmp_serde::from_slice(&payload)?;
        Ok((saved.version == CURSOR_VERSION).then_some(saved.cursor))
    }
    /// Replace messenger `name`'s saved reading position.
    pub fn put_messenger_cursor(&self, name: &str, cursor: &SavedCursor) -> Result<()> {
        let payload = rmp_serde::to_vec_named(&StoredCursor {
            version: CURSOR_VERSION,
            cursor: cursor.clone(),
        })?;
        self.db.execute(
            "INSERT INTO messenger_cursors(messenger,payload) VALUES(?1,?2) ON CONFLICT(messenger) DO UPDATE SET payload=excluded.payload",
            params![name, payload],
        )?;
        Ok(())
    }
    /// This extension's persisted value for `key`.
    pub fn extension_state(&self, extension: &str, key: &str) -> Result<Option<Vec<u8>>> {
        Ok(self
            .db
            .query_row(
                "SELECT value FROM extension_state WHERE extension=?1 AND key=?2",
                params![extension, key],
                |row| row.get(0),
            )
            .optional()?)
    }
    /// Forget everything an extension stored.
    pub fn clear_extension_state(&mut self, extension: &str) -> Result<()> {
        self.db.execute(
            "DELETE FROM extension_state WHERE extension=?1",
            params![extension],
        )?;
        Ok(())
    }
    /// Replace or delete one entry, refusing writes past `quota`.
    pub fn put_extension_state(
        &mut self,
        extension: &str,
        key: &str,
        value: Option<&[u8]>,
        quota: StateQuota,
    ) -> Result<StatePut> {
        let tx = self.db.transaction()?;
        tx.execute(
            "DELETE FROM extension_state WHERE extension=?1 AND key=?2",
            params![extension, key],
        )?;
        if let Some(value) = value {
            let (entries, bytes): (u64, u64) = tx.query_row(
                "SELECT COUNT(*), COALESCE(SUM(LENGTH(key) + LENGTH(value)), 0) FROM extension_state WHERE extension=?1",
                [extension],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            if entries >= quota.entries || bytes + (key.len() + value.len()) as u64 > quota.bytes {
                // Dropping the transaction keeps the previous value.
                return Ok(StatePut::Quota);
            }
            tx.execute(
                "INSERT INTO extension_state(extension,key,value) VALUES(?1,?2,?3)",
                params![extension, key, value],
            )?;
        }
        tx.commit()?;
        Ok(StatePut::Stored)
    }
    pub fn thread(&self, id: Id) -> Result<&Thread> {
        self.state
            .threads
            .iter()
            .find(|t| t.id == id)
            .ok_or(StoreError::ThreadNotFound)
    }
    pub fn thread_mut(&mut self, id: Id) -> Result<&mut Thread> {
        self.state
            .threads
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or(StoreError::ThreadNotFound)
    }
}
/// Bounds on one extension's persisted state.
#[derive(Debug, Clone, Copy)]
pub struct StateQuota {
    pub entries: u64,
    pub bytes: u64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatePut {
    Stored,
    Quota,
}

/// Summaries of the bundled extensions, keeping the user's enable choice and
/// only those grants the current manifest still requests: an update never
/// inherits a newly requested capability. Installed extensions follow
/// unchanged, unless a bundled one now has their id.
fn bundled_plugins(previous: &[PluginSummary]) -> Result<Vec<PluginSummary>> {
    let builtins = a206_extensions::builtins().map_err(StoreError::Builtin)?;
    let mut plugins: Vec<PluginSummary> = builtins
        .iter()
        .map(|builtin| {
            let earlier = previous.iter().find(|p| {
                p.id == builtin.manifest.id && p.source == a206_core::PluginSource::Bundled
            });
            let offered = |c: &&Capability| {
                !matches!(c, Capability::UseSecret | Capability::ManageCredentials)
            };
            let granted = match earlier {
                Some(prev) => {
                    let mut granted = prev.granted.clone();
                    // A capability the update newly asks for is granted as
                    // on a fresh install, as the project owner chose: the
                    // user never saw it to withhold it. One the user saw
                    // and withheld stays withheld. Web is the exception:
                    // Network carries it (D-24), so withholding Network
                    // keeps it withheld (INT-084).
                    granted.extend(
                        builtin
                            .manifest
                            .capabilities
                            .iter()
                            .filter(offered)
                            .filter(|c| **c != Capability::Web && !prev.capabilities.contains(c)),
                    );
                    Capability::implied(&mut granted);
                    granted
                }
                None => builtin
                    .manifest
                    .capabilities
                    .iter()
                    .filter(offered)
                    .copied()
                    .collect(),
            };
            // Extensions declaring lifecycle hooks arrive disabled by default
            // until the user explicitly enables them (INT-027, AUTH-042).
            let enabled = match earlier {
                Some(prev) => {
                    prev.enabled && (builtin.manifest.hooks.is_empty() || !prev.hooks.is_empty())
                }
                None => builtin.manifest.hooks.is_empty(),
            };
            builtin.manifest.summary(enabled, &granted)
        })
        .collect();
    let installed: Vec<PluginSummary> = previous
        .iter()
        .filter(|p| {
            matches!(p.source, a206_core::PluginSource::Installed { .. })
                && !plugins.iter().any(|b| b.id == p.id)
        })
        .cloned()
        .collect();
    plugins.extend(installed);
    Ok(plugins)
}

/// Mark every run the history still shows as running ended unrecorded, and
/// every reply it shows as posting unrecorded: neither survives a restart,
/// and recovery has settled each job's latest.
fn unrecorded(tx: &rusqlite::Transaction<'_>) -> Result<()> {
    let mut stmt = tx.prepare("SELECT run, payload FROM job_runs")?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (key, payload) in rows {
        let mut run: JobRun = rmp_serde::from_slice(&payload)?;
        let posting = run.delivery == Some(Delivery::Posting);
        if posting {
            run.delivery = Some(Delivery::Unrecorded);
        }
        if run.outcome == JobOutcome::Running || posting {
            if run.outcome == JobOutcome::Running {
                run.outcome = JobOutcome::Unrecorded;
            }
            tx.execute(
                "UPDATE job_runs SET payload=?1 WHERE run=?2",
                params![rmp_serde::to_vec_named(&run)?, key],
            )?;
        }
    }
    Ok(())
}

/// Keep `job`'s latest run in its history, which holds its newest
/// [`MAX_JOB_RUNS`] runs; a removed job's history goes with it.
fn record_run(tx: &rusqlite::Transaction<'_>, state: &Snapshot, job: Id) -> Result<()> {
    let key = job.to_string();
    let Some(found) = state.jobs.iter().find(|j| j.id == job) else {
        tx.execute("DELETE FROM job_runs WHERE job=?1", [&key])?;
        return Ok(());
    };
    let Some(run) = &found.last else {
        return Ok(());
    };
    tx.execute(
        "INSERT INTO job_runs(job,run,payload) VALUES(?1,?2,?3) ON CONFLICT(run) DO UPDATE SET payload=excluded.payload",
        params![key, run.id.to_string(), rmp_serde::to_vec_named(run)?],
    )?;
    tx.execute(
        "DELETE FROM job_runs WHERE job=?1 AND seq NOT IN (SELECT seq FROM job_runs WHERE job=?1 ORDER BY seq DESC LIMIT ?2)",
        params![key, MAX_JOB_RUNS],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_bundled_update_grants_what_it_newly_asks_for_but_not_what_was_withheld() {
        use Capability::{Network, Web, WriteWorkspace};
        use std::collections::BTreeSet;
        let fresh = bundled_plugins(&[]).unwrap();
        let web = |plugins: &[PluginSummary]| {
            plugins
                .iter()
                .find(|p| p.id == crate::extension_host::WEB_EXTENSION)
                .unwrap()
                .clone()
        };
        assert_eq!(web(&fresh).granted, [Web, WriteWorkspace].into());
        // Saved by a version that asked only for `network`.
        let saved = |granted: BTreeSet<Capability>| PluginSummary {
            capabilities: [Network].into(),
            granted,
            ..web(&fresh)
        };
        let updated = web(&bundled_plugins(&[saved([Network].into())]).unwrap());
        assert_eq!(updated.granted, [Web, WriteWorkspace].into());
        // Withholding `network` withholds `web`, but not what is new.
        let updated = web(&bundled_plugins(&[saved(BTreeSet::new())]).unwrap());
        assert_eq!(updated.granted, [WriteWorkspace].into());
        // Asked for before and withheld: stays withheld.
        let seen = PluginSummary {
            capabilities: [Web, WriteWorkspace].into(),
            granted: [Web].into(),
            ..web(&fresh)
        };
        assert_eq!(
            web(&bundled_plugins(&[seen]).unwrap()).granted,
            [Web].into()
        );
    }
    #[test]
    fn a_trigger_table_made_before_cutoffs_is_brought_up_to_date() {
        use a206_core::{
            schedule::Schedule,
            tickets::{TicketKind, TicketPriority},
            triggers::{TicketTemplate, Trigger, TriggerAction, TriggerSource},
        };
        let directory = tempfile::tempdir().unwrap();
        let old = Connection::open(directory.path().join("state.sqlite3")).unwrap();
        old.execute_batch(
            "CREATE TABLE triggers(id TEXT PRIMARY KEY, project TEXT NOT NULL, payload BLOB NOT NULL);",
        )
        .unwrap();
        drop(old);
        let mut store = Store::open(directory.path()).unwrap();
        let trigger = Trigger {
            id: Id::new_v4(),
            name: "n".into(),
            project: Id::new_v4(),
            agent: "a".into(),
            source: TriggerSource::Clock {
                schedule: Schedule::At { at: 2 },
            },
            action: TriggerAction::OpenTicket {
                template: TicketTemplate {
                    kind: TicketKind::Task,
                    title: "t".into(),
                    brief: String::new(),
                    acceptance: vec![],
                    priority: TicketPriority::Normal,
                    parent: None,
                    links: vec![],
                },
                coalesce: true,
            },
            enabled: true,
            author: Default::default(),
            created: 1,
            next: Some(2),
            last: None,
            opened: None,
            cursor: None,
            revision: 1,
        };
        let fired = Fired {
            writes: vec![TriggerWrite::Save(Box::new(trigger.clone()))],
            ..Fired::default()
        };
        store
            .persist_triggers(&fired, &[trigger.project], &[], &[])
            .unwrap();
        assert_eq!(store.trigger(trigger.id).unwrap(), Some(trigger.clone()));
        assert_eq!(store.trigger_cutoff(trigger.id).unwrap(), 0);
        drop(store);
        // Opening it again changes nothing.
        Store::open(directory.path()).unwrap();
    }

    #[test]
    fn a_restart_leaves_running_firings_and_posts_unrecorded() {
        use a206_core::{
            schedule::{Delivery, Schedule},
            triggers::{Firing, FiringOutcome, Trigger, TriggerAction, TriggerSource},
        };
        let directory = tempfile::tempdir().unwrap();
        let mut store = Store::open(directory.path()).unwrap();
        let firing = |outcome, delivery| Firing {
            id: Id::new_v4(),
            at: 1,
            due: None,
            by_hand: true,
            chain: vec![],
            outcome,
            ended: None,
            delivery,
        };
        let mut trigger = Trigger {
            id: Id::new_v4(),
            name: "n".into(),
            project: Id::new_v4(),
            agent: "a".into(),
            source: TriggerSource::Clock {
                schedule: Schedule::At { at: 2 },
            },
            action: TriggerAction::SendMessage {
                conversation: Id::new_v4(),
                text: "t".into(),
                deliver_to: Some("hook".into()),
            },
            enabled: true,
            author: Default::default(),
            created: 1,
            next: None,
            last: Some(firing(FiringOutcome::Running, None)),
            opened: None,
            cursor: None,
            revision: 1,
        };
        let earlier = trigger.last.clone().unwrap();
        let save = |store: &mut Store, trigger: &Trigger| {
            let fired = Fired {
                writes: vec![TriggerWrite::Save(Box::new(trigger.clone()))],
                ..Fired::default()
            };
            store
                .persist_triggers(&fired, &[trigger.project], &[], &[])
                .unwrap();
        };
        save(&mut store, &trigger);
        trigger.last = Some(firing(FiringOutcome::Complete, Some(Delivery::Posting)));
        save(&mut store, &trigger);
        drop(store);
        let store = Store::open(directory.path()).unwrap();
        let last = store.trigger(trigger.id).unwrap().unwrap().last.unwrap();
        assert_eq!(last.outcome, FiringOutcome::Complete);
        assert_eq!(last.delivery, Some(Delivery::Unrecorded));
        let history = store.trigger_firings(trigger.id).unwrap();
        let older = history.iter().find(|f| f.id == earlier.id).unwrap();
        assert_eq!(older.outcome, FiringOutcome::Unrecorded);
        assert_eq!(history[0].delivery, Some(Delivery::Unrecorded));
    }
    #[test]
    fn a_closed_store_is_free_while_a_starting_child_holds_a_copy_of_its_lock() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        // What a child forked by another thread holds until it execs.
        let copy = store._lock.0.try_clone().unwrap();
        assert!(matches!(
            Store::open(directory.path()),
            Err(StoreError::Owned(error)) if error.kind() == std::io::ErrorKind::WouldBlock
        ));
        drop(store);
        let reopened = Store::open(directory.path()).unwrap();
        drop(copy);
        drop(reopened);
        Store::open(directory.path()).unwrap();
    }
    #[test]
    fn persist_all_publishes_every_event_with_one_snapshot() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = Store::open(directory.path()).unwrap();
        let before = store.state.last_event;
        let (a, b) = (Id::new_v4(), Id::new_v4());
        store
            .persist_all(vec![
                EventKind::ProjectChanged { id: a },
                EventKind::ThreadChanged { id: b },
            ])
            .unwrap();
        let events = store.events(before).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].kind, EventKind::ProjectChanged { id: a });
        assert_eq!(events[1].kind, EventKind::ThreadChanged { id: b });
        drop(store);
        // The snapshot written once already counts both.
        let reopened = Store::open(directory.path()).unwrap();
        assert_eq!(reopened.state.last_event, before + 2);
    }

    #[test]
    fn messenger_positions_survive_reopening_and_other_versions_are_ignored() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        let (name, other) = (Id::new_v4().to_string(), Id::new_v4().to_string());
        assert_eq!(store.messenger_cursor(&name).unwrap(), None);
        let cursor = |next: String| SavedCursor {
            kind: MessengerKind::Matrix,
            account: Id::new_v4().to_string(),
            next: Some(next),
            handled: [Id::new_v4().to_string()].into(),
        };
        let first = cursor(Id::new_v4().to_string());
        store.put_messenger_cursor(&name, &first).unwrap();
        let second = cursor(Id::new_v4().to_string());
        store.put_messenger_cursor(&name, &second).unwrap();
        // A position written by a later format.
        let newer = rmp_serde::to_vec_named(&StoredCursor {
            version: CURSOR_VERSION + 1,
            cursor: first,
        })
        .unwrap();
        store
            .db
            .execute(
                "INSERT INTO messenger_cursors(messenger,payload) VALUES(?1,?2)",
                params![other, newer],
            )
            .unwrap();
        drop(store);
        let reopened = Store::open(directory.path()).unwrap();
        assert_eq!(reopened.messenger_cursor(&name).unwrap(), Some(second));
        assert_eq!(reopened.messenger_cursor(&other).unwrap(), None);
    }
    #[test]
    fn reopening_keeps_installed_extensions_but_not_over_bundled_ids() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = Store::open(directory.path()).unwrap();
        let bundled = store.state.plugins[0].clone();
        let installed = |id: &str| PluginSummary {
            id: id.into(),
            enabled: true,
            source: a206_core::PluginSource::Installed {
                digest: Id::new_v4().simple().to_string(),
            },
            ..bundled.clone()
        };
        let kept = installed(&format!("test.{}", Id::new_v4().simple()));
        // A bundled extension that now has an installed extension's id wins.
        store.state.plugins.push(kept.clone());
        store.state.plugins.push(installed(&bundled.id));
        store.persist(None).unwrap();
        drop(store);
        let restored = Store::open(directory.path()).unwrap();
        let plugins = &restored.state.plugins;
        assert!(plugins.contains(&kept));
        assert_eq!(plugins.iter().filter(|p| p.id == bundled.id).count(), 1);
        assert!(plugins.contains(&bundled));
    }
    #[test]
    fn restart_retires_only_the_owned_joshua_connection() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = Store::open(directory.path()).unwrap();
        let make_provider = || ProviderConfig {
            id: Id::new_v4(),
            label: Id::new_v4().to_string(),
            base_url: "http://127.0.0.1:9876/v1".into(),
            credential: None,
            api: Default::default(),
            shared: false,
        };
        let owned = make_provider();
        let user = make_provider();
        store.state.settings.providers = vec![owned.clone(), user.clone()];
        store.state.managed_joshua_provider = Some(owned.id);
        store.persist(None).unwrap();
        drop(store);
        let restored = Store::open(directory.path()).unwrap();
        assert_eq!(restored.state.settings.providers, vec![user]);
        assert!(restored.state.managed_joshua_provider.is_none());
        assert_eq!(restored.state.settings.revision, 1);
    }
    #[test]
    fn a_reopened_store_reads_a_renamed_tools_setting_under_its_new_name() {
        use a206_core::{Mode, Thread, ToolPermission};
        let directory = tempfile::tempdir().unwrap();
        let mut store = Store::open(directory.path()).unwrap();
        let mut thread = Thread::new(Id::new_v4().to_string(), Mode::Chat);
        thread
            .tool_permissions
            .insert("subagent_spawn".into(), ToolPermission::Allow);
        let id = thread.id;
        store.state.threads.push(thread);
        store.persist(None).unwrap();
        drop(store);
        let restored = Store::open(directory.path()).unwrap();
        let permissions = &restored.thread(id).unwrap().tool_permissions;
        assert_eq!(
            permissions,
            &[("helper_spawn".to_owned(), ToolPermission::Allow)].into()
        );
    }
    #[test]
    fn restart_keeps_messages_steered_to_an_interrupted_run_after_it_and_lifts_its_pause() {
        use a206_core::{CodingBackend, Message, Mode, Role, Thread};
        let directory = tempfile::tempdir().unwrap();
        let mut store = Store::open(directory.path()).unwrap();
        let mut thread = Thread::new(Id::new_v4().to_string(), Mode::Chat);
        thread.state = RunState::Running;
        let message = |text: String| Message::new(Role::User, text, 0, CodingBackend::Native);
        let earlier = message(Id::new_v4().to_string());
        let steered = message(Id::new_v4().to_string());
        thread.messages.push(earlier.clone());
        thread.steering.push(steered.clone());
        (thread.paused, thread.held) = (true, true);
        let id = thread.id;
        store.state.threads.push(thread);
        store.persist(None).unwrap();
        drop(store);
        let restored = Store::open(directory.path()).unwrap();
        let thread = restored.thread(id).unwrap();
        assert_eq!(thread.state, RunState::Failed);
        assert!(thread.steering.is_empty());
        assert_eq!(thread.messages, vec![earlier, steered]);
        assert!(!thread.paused && !thread.held);
    }
    #[test]
    fn restart_expires_approvals_and_questions_and_cancels_unfinished_tool_calls() {
        use a206_core::{
            ApprovalRequest, Message, Mode, Role, Thread, ToolCall, ToolCallState, UserPrompt,
        };
        let directory = tempfile::tempdir().unwrap();
        let mut store = Store::open(directory.path()).unwrap();
        let mut thread = Thread::new(Id::new_v4().to_string(), Mode::Chat);
        let mut message = Message::new(Role::Assistant, String::new(), 0, thread.backend);
        let call = |state| ToolCall {
            id: Id::new_v4().to_string(),
            generated_id: false,
            tool: Id::new_v4().simple().to_string(),
            arguments: "{}".into(),
            digest: Id::new_v4().to_string(),
            healed: false,
            state,
            output: None,
            error: None,
            signature: None,
            reduction: None,
            redactions: Vec::new(),
            injection: Vec::new(),
            repeated: None,
            steps: Vec::new(),
            timing: None,
            hook_notes: Vec::new(),
        };
        // A graph run whose step waited for approval (GRF-026).
        let mut graph = call(ToolCallState::Running);
        graph.steps = vec![
            call(ToolCallState::Succeeded),
            call(ToolCallState::AwaitingApproval),
        ];
        message.tool_calls = vec![
            call(ToolCallState::AwaitingApproval),
            call(ToolCallState::Succeeded),
            graph,
        ];
        let pending = &message.tool_calls[0];
        thread.approvals.push(ApprovalRequest {
            id: Id::new_v4(),
            message: message.id,
            call: pending.id.clone(),
            tool: pending.tool.clone(),
            arguments: pending.arguments.clone(),
            digest: pending.digest.clone(),
            capabilities: Default::default(),
            requested_at: 0,
        });
        thread.prompts.push(UserPrompt {
            id: Id::new_v4(),
            call: Id::new_v4().to_string(),
            question: Id::new_v4().to_string(),
            choices: vec![],
            other: true,
            requested_at: 0,
        });
        thread.messages.push(message);
        thread.state = RunState::Running;
        let id = thread.id;
        store.state.threads.push(thread);
        store.persist(None).unwrap();
        drop(store);
        let restored = Store::open(directory.path()).unwrap();
        let thread = restored.thread(id).unwrap();
        assert!(thread.approvals.is_empty());
        assert!(thread.prompts.is_empty());
        let states: Vec<_> = thread.messages[0]
            .tool_calls
            .iter()
            .map(|c| c.state)
            .collect();
        assert_eq!(
            states,
            vec![
                ToolCallState::Cancelled,
                ToolCallState::Succeeded,
                ToolCallState::Cancelled
            ]
        );
        assert!(thread.messages[0].tool_calls[0].error.is_some());
        let steps: Vec<_> = thread.messages[0].tool_calls[2]
            .steps
            .iter()
            .map(|c| c.state)
            .collect();
        assert_eq!(
            steps,
            vec![ToolCallState::Succeeded, ToolCallState::Cancelled]
        );
        assert!(thread.messages[0].tool_calls[2].steps[1].error.is_some());
    }
    #[test]
    fn restart_during_a_compaction_restores_the_previous_run_state() {
        use a206_core::{Mode, Thread};
        let directory = tempfile::tempdir().unwrap();
        let mut store = Store::open(directory.path()).unwrap();
        let report =
            a206_core::ErrorReport::new(a206_core::ErrorKind::Storage, Id::new_v4().to_string());
        let mut ids = vec![];
        // A compaction of a completed and of a failed conversation, and a run.
        for (prior, compacting) in [
            (RunState::Complete, true),
            (RunState::Failed, true),
            (RunState::Complete, false),
        ] {
            let mut thread = Thread::new(Id::new_v4().to_string(), Mode::Chat);
            thread.state = RunState::Running;
            if compacting {
                thread.compacting = Some(prior.clone());
                thread.error = (prior == RunState::Failed).then(|| report.clone());
            }
            ids.push(thread.id);
            store.state.threads.push(thread);
        }
        store.persist(None).unwrap();
        drop(store);
        let restored = Store::open(directory.path()).unwrap();
        let state = |i: usize| restored.thread(ids[i]).unwrap();
        assert_eq!(state(0).state, RunState::Complete);
        assert_eq!(state(0).error, None);
        assert_eq!(state(0).compacting, None);
        assert_eq!(state(1).state, RunState::Failed);
        assert_eq!(state(1).error, Some(report));
        // A run in progress is still reported as interrupted.
        assert_eq!(state(2).state, RunState::Failed);
        assert_eq!(
            state(2).error.as_ref().unwrap().kind,
            a206_core::ErrorKind::Unavailable
        );
    }
    #[test]
    fn pending_replays_reference_their_request() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        let id = Id::new_v4();
        assert!(store.begin(id, &Command::Shutdown).unwrap().is_none());
        let Some(Reply::Error(report)) = store.begin(id, &Command::Shutdown).unwrap() else {
            panic!("a pending request must replay as an error");
        };
        assert_eq!(report.kind, a206_core::ErrorKind::Conflict);
        assert_eq!(report.correlation, Some(id));
    }
    #[test]
    fn extension_grants_survive_restart_within_the_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let builtin = a206_extensions::builtins().unwrap().remove(0);
        let requested = builtin.manifest.capabilities.clone();
        let outside = [
            Capability::Execute,
            Capability::Network,
            Capability::UseSecret,
        ]
        .into_iter()
        .find(|c| !requested.contains(c))
        .unwrap();
        {
            let mut store = Store::open(dir.path()).unwrap();
            let plugin = store
                .state
                .plugins
                .iter_mut()
                .find(|p| p.id == builtin.manifest.id)
                .unwrap();
            assert_eq!(
                plugin.granted, requested,
                "bundled extensions start with their safe declared capabilities granted"
            );
            plugin.enabled = false;
            plugin.granted = [outside].into_iter().collect();
            store.persist(None).unwrap();
        }
        let store = Store::open(dir.path()).unwrap();
        let plugin = store
            .state
            .plugins
            .iter()
            .find(|p| p.id == builtin.manifest.id)
            .unwrap();
        assert!(!plugin.enabled);
        assert!(
            plugin.granted.is_empty(),
            "revoked grants stay revoked and out-of-manifest grants are clamped"
        );
    }
    fn key() -> StoreKey {
        StoreKey::new(format!(
            "{}{}",
            Id::new_v4().simple(),
            Id::new_v4().simple()
        ))
        .unwrap()
    }

    /// Every byte the database, its write-ahead log and journal hold.
    fn on_disk(root: &Path) -> Vec<u8> {
        let mut bytes = vec![];
        for entry in std::fs::read_dir(root).unwrap() {
            let path = entry.unwrap().path();
            if path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("state.sqlite3")
            {
                bytes.extend(std::fs::read(path).unwrap());
            }
        }
        bytes
    }

    /// ENV-017: every committed change to the providers, whatever wrote it,
    /// reaches the file the vault broker lists to environments; a sealed
    /// store writes none.
    #[test]
    fn committed_providers_are_written_for_environments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(a206_broker::SHARED_PROVIDERS_FILE);
        let mut store = Store::open(dir.path()).unwrap();
        let listed = || std::fs::read_to_string(&path).unwrap();
        assert!(!listed().contains("base_url"));
        let id = Id::new_v4();
        store.state.settings.providers.push(ProviderConfig {
            id,
            label: "Joshua".into(),
            base_url: "http://127.0.0.1:8080/v1".into(),
            credential: Some("joshua-key".into()),
            api: ProviderApi::OpenAi,
            shared: false,
        });
        store.persist(Some(EventKind::SettingsChanged)).unwrap();
        assert!(listed().contains(&id.to_string()), "{}", listed());
        assert!(listed().contains("joshua-key"));
        store.state.settings.providers.clear();
        store.persist(Some(EventKind::SettingsChanged)).unwrap();
        assert!(!listed().contains(&id.to_string()));

        // Narrowed before a removal commits: a crash meanwhile lists less.
        store.state.settings.providers.push(ProviderConfig {
            id,
            label: "Joshua".into(),
            base_url: "http://127.0.0.1:8080/v1".into(),
            credential: Some("joshua-key".into()),
            api: ProviderApi::OpenAi,
            shared: false,
        });
        store.persist(None).unwrap();
        assert!(listed().contains(&id.to_string()));
        store.state.settings.providers.clear();
        store.narrow_listing();
        assert!(!listed().contains(&id.to_string()));
        store.persist(None).unwrap();
        // A listing that cannot be replaced is removed, never left outdated.
        std::fs::create_dir(path.with_extension("toml.new")).unwrap();
        store.state.settings.providers.push(ProviderConfig {
            id: Id::new_v4(),
            label: "Other".into(),
            base_url: "https://api.example.com/v1".into(),
            credential: None,
            api: ProviderApi::OpenAi,
            shared: false,
        });
        store.persist(Some(EventKind::SettingsChanged)).unwrap();
        assert!(!path.exists());
        assert!(
            dir.path()
                .join(a206_broker::SHARED_PROVIDERS_MARKER)
                .exists()
        );

        let sealed = tempfile::tempdir().unwrap();
        let mut store = Store::open_sealed(sealed.path(), &key()).unwrap();
        store.persist(Some(EventKind::SettingsChanged)).unwrap();
        assert!(
            !sealed
                .path()
                .join(a206_broker::SHARED_PROVIDERS_FILE)
                .exists()
        );
    }

    /// ENV-003, ENV-006: a sealed store keeps its content encrypted on disk,
    /// reopens with its key, and refuses another key, no key, or a plain
    /// database.
    #[test]
    fn sealed_state_is_encrypted_and_opens_only_with_its_key() {
        let dir = tempfile::tempdir().unwrap();
        let (sealed, other) = (key(), key());
        let marker = Id::new_v4().to_string();
        let quota = StateQuota {
            entries: 4,
            bytes: 1024,
        };
        {
            let mut store = Store::open_sealed(dir.path(), &sealed).unwrap();
            store
                .put_extension_state("e", "k", Some(marker.as_bytes()), quota)
                .unwrap();
            store.persist(None).unwrap();
            // Checked while the log is still open, then after it closes.
            let bytes = on_disk(dir.path());
            assert!(!bytes.windows(marker.len()).any(|w| w == marker.as_bytes()));
            assert!(!bytes.windows(15).any(|w| w == b"SQLite format 3"));
        }
        let bytes = on_disk(dir.path());
        assert!(!bytes.windows(marker.len()).any(|w| w == marker.as_bytes()));
        let store = Store::open_sealed(dir.path(), &sealed).unwrap();
        assert_eq!(
            store.extension_state("e", "k").unwrap(),
            Some(marker.clone().into_bytes())
        );
        drop(store);
        assert!(matches!(
            Store::open_sealed(dir.path(), &other),
            Err(StoreError::Sealed(_))
        ));
        assert!(matches!(
            Store::open(dir.path()),
            Err(StoreError::Sealed(_))
        ));
        // An environment's directory never opens unsealed, even before its
        // sealed gateway has made a database there.
        let fresh = tempfile::tempdir().unwrap();
        std::fs::write(fresh.path().join(a206_broker::ENVIRONMENT_MARKER), b"").unwrap();
        assert!(matches!(
            Store::open(fresh.path()),
            Err(StoreError::Environment)
        ));
        // A plain profile cannot be opened as a sealed one.
        let plain = tempfile::tempdir().unwrap();
        drop(Store::open(plain.path()).unwrap());
        assert!(matches!(
            Store::open_sealed(plain.path(), &sealed),
            Err(StoreError::Sealed(_))
        ));
    }

    #[test]
    fn store_keys_are_checked_and_never_printed() {
        assert!(matches!(
            StoreKey::new("ab".into()),
            Err(StoreError::StoreKey)
        ));
        assert!(matches!(
            StoreKey::new("g".repeat(64)),
            Err(StoreError::StoreKey)
        ));
        let hex = "a".repeat(64);
        assert_eq!(
            format!("{:?}", StoreKey::new(hex).unwrap()),
            "StoreKey([REDACTED])"
        );
    }

    #[test]
    fn extension_state_is_scoped_and_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        let quota = StateQuota {
            entries: 2,
            bytes: 64,
        };
        let (a, b) = (Id::new_v4().to_string(), Id::new_v4().to_string());
        let put = |store: &mut Store, ext: &str, key: &str, value: Option<&[u8]>| {
            store.put_extension_state(ext, key, value, quota).unwrap()
        };
        assert_eq!(put(&mut store, &a, "k", Some(b"1")), StatePut::Stored);
        assert_eq!(store.extension_state(&b, "k").unwrap(), None);
        assert_eq!(put(&mut store, &a, "k", Some(b"2")), StatePut::Stored);
        assert_eq!(put(&mut store, &a, "j", Some(b"3")), StatePut::Stored);
        assert_eq!(put(&mut store, &a, "i", Some(b"4")), StatePut::Quota);
        assert_eq!(put(&mut store, &a, "k", Some(&[0; 64])), StatePut::Quota);
        // A refused write keeps the earlier value.
        assert_eq!(store.extension_state(&a, "k").unwrap(), Some(b"2".to_vec()));
        assert_eq!(put(&mut store, &a, "k", None), StatePut::Stored);
        assert_eq!(store.extension_state(&a, "k").unwrap(), None);
    }
    #[test]
    fn journal_and_dedup_survive_restart() {
        let dir = tempfile::tempdir().unwrap();
        let id = Id::new_v4();
        {
            let mut s = Store::open(dir.path()).unwrap();
            assert!(s.begin(id, &Command::Shutdown).unwrap().is_none());
            s.finish(id, &Reply::Ok).unwrap();
            s.persist(Some(EventKind::SettingsChanged)).unwrap();
        }
        let mut s = Store::open(dir.path()).unwrap();
        assert_eq!(s.begin(id, &Command::Shutdown).unwrap(), Some(Reply::Ok));
        assert!(s.begin(id, &Command::Snapshot).is_err());
        assert_eq!(s.events(0).unwrap().len(), 1);
        assert!(s.events(u64::MAX).is_err());
    }
}
