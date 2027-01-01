//! Gateway owns state. Trusted UI commands and untrusted agent tools are separate APIs.
use crate::{
    error::check,
    provider::{self, now},
    store::{Store, StoreError},
    transport,
};
use a206_core::*;
use a206_protocol::{Request, Response};
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};
use tokio::io::AsyncWriteExt;
mod app_desk;
pub(crate) mod browse;
mod compaction;
mod folder_grants;
mod mcp_servers;
mod memory_flush;
mod run;
pub(crate) use run::current_capabilities;
/// Snapshot bytes a user message needs beyond its text and attachments.
const MESSAGE_OVERHEAD: usize = 4096;
mod messengers;
pub use compaction::{CompactionError, THRESHOLD_PERCENT as COMPACTION_THRESHOLD_PERCENT};
pub(crate) use mcp_servers::McpClient;
pub use mcp_servers::{McpAppBridgeOutcome, McpOffer, McpOffers};
pub use run::{OUTPUT_RULES, RunError, ToolError};
mod delegation;
mod downloads;
mod graphs;
mod held;
mod hooks;
mod identity;
mod lending;
mod model_downloads;
mod plans;
mod pushes;
mod schedules;
mod statuses;
pub use lending::{LendTerms, Lending};
pub use plans::Plans;
pub use pushes::Pushes;
mod imports;
mod migration;
mod operations;
mod pause;
mod peers;
mod profiles;
mod skills;
mod staffing;
mod steering;
mod threads;
mod ticket_work;
pub use threads::SubscribeOutcome;
pub use ticket_work::StartedTicket;
mod ticket_desk;
pub use downloads::{DownloadItem, DownloadsDesk};
pub use graphs::GraphDesk;
pub use ticket_desk::{DeskEdit, DeskPart, DeskQuery, DeskTicket, READ_BUDGET, TicketDesk};
pub use triggers::{AgentAction, FIRE_BURST, FIRE_SPREAD, TriggerDesk};
mod tickets;
mod triggers;
pub(crate) mod trust;
mod watchers;
pub use crate::skill_tool::SkillOffer;
pub use delegation::{Caller, Child, Delegator, DelegatorError, Reservation, Spawn};
pub use messengers::Outbox;
mod web_search;
pub use app_desk::AppDesk;
pub use schedules::{Jobs, MAX_AGENT_JOBS};
pub use statuses::Statuses;
pub use web_search::Searcher;

/// Streamed reply text that is not final yet. It is published as the
/// thread's assistant message at most every [`PartialReply::INTERVAL`], so a
/// fast stream does not rewrite the journal for every delta, and the newest
/// text is never left unpublished for longer than that.
#[derive(Default)]
struct PartialReply {
    message: Option<Id>,
    text: String,
    /// Streamed reasoning, kept beside the text for display.
    reasoning: String,
    /// Reasoning beyond the kept limit was dropped.
    reasoning_shortened: bool,
    /// Text or reasoning changed since it was last written to the thread.
    dirty: bool,
    published: Option<tokio::time::Instant>,
    /// When the response's request was sent and its first output arrived,
    /// in milliseconds since the Unix epoch (RUN-080).
    started: u64,
    first_output: Option<u64>,
}
impl PartialReply {
    /// A response whose request is sent now.
    fn starting() -> Self {
        Self {
            started: a206_core::now_millis(),
            ..Self::default()
        }
    }
    fn timing(&self) -> a206_core::Timing {
        a206_core::Timing {
            first_output: self.first_output,
            ..a206_core::Timing::starting(self.started)
        }
    }
    const INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);
    /// Apply streamed text; `true` when it should be published now.
    fn update(&mut self, update: crate::backends::Progress) -> bool {
        match update {
            crate::backends::Progress::Text(text) => self.text = text,
            crate::backends::Progress::Delta(delta) => self.text.push_str(&delta),
            crate::backends::Progress::Reasoning { text, shortened } => {
                self.reasoning.push_str(&text);
                self.reasoning_shortened |= shortened;
            }
            crate::backends::Progress::Activity(_) => return false,
        }
        if self.first_output.is_none() {
            self.first_output = Some(a206_core::now_millis());
        }
        self.dirty = true;
        self.due()
            .is_some_and(|due| due <= tokio::time::Instant::now())
    }
    /// When unpublished text should be published.
    fn due(&self) -> Option<tokio::time::Instant> {
        self.dirty.then(|| {
            self.published
                .map_or_else(tokio::time::Instant::now, |at| at + Self::INTERVAL)
        })
    }
    /// Write the text into the reply message, creating it once there is text.
    fn apply(&mut self, thread: &mut Thread) {
        self.dirty = false;
        let found = self
            .message
            .and_then(|id| thread.messages.iter_mut().find(|m| m.id == id));
        if let Some(existing) = found {
            existing.text.clone_from(&self.text);
            existing.reasoning.clone_from(&self.reasoning);
            existing.reasoning_shortened = self.reasoning_shortened;
            let timing = existing.timing.get_or_insert_with(|| self.timing());
            timing.first_output = timing.first_output.or(self.first_output);
        } else if !self.text.is_empty() || !self.reasoning.is_empty() {
            let id = *self.message.get_or_insert_with(Id::new_v4);
            thread.messages.push(Message {
                id,
                role: Role::Assistant,
                text: self.text.clone(),
                attachments: vec![],
                images: vec![],
                at: now(),
                backend: thread.backend,
                tool_calls: vec![],
                compaction: None,
                reasoning: self.reasoning.clone(),
                reasoning_shortened: self.reasoning_shortened,
                timing: Some(self.timing()),
            });
        }
    }
    /// Publish the current text as a durable thread change.
    fn publish(&mut self, store: &mut Store, id: Id) -> Result<(), GatewayError> {
        self.apply(store.thread_mut(id)?);
        store.persist(Some(EventKind::ThreadChanged { id }))?;
        self.published = Some(tokio::time::Instant::now());
        Ok(())
    }
    /// Replace streamed text with the final reply, which always gets a
    /// message; returns that message's ID. `reasoning` is the reply's final
    /// reasoning and whether it was shortened, when the backend reports it.
    fn finish(
        mut self,
        thread: &mut Thread,
        text: String,
        reasoning: Option<(String, bool)>,
        output_tokens: Option<u64>,
    ) -> Id {
        self.text = text;
        if let Some((reasoning, shortened)) = reasoning {
            self.reasoning = reasoning;
            self.reasoning_shortened = shortened;
        }
        let id = *self.message.get_or_insert_with(Id::new_v4);
        if !thread.messages.iter().any(|m| m.id == id) {
            let mut message = Message::new(Role::Assistant, String::new(), now(), thread.backend);
            message.id = id;
            message.timing = Some(self.timing());
            thread.messages.push(message);
        }
        self.apply(thread);
        self.close(thread, output_tokens);
        id
    }
    /// Write what is left and mark the reply's response ended without a
    /// finished response: failed or cancelled.
    fn end(mut self, thread: &mut Thread) {
        self.apply(thread);
        self.close(thread, None);
    }
    fn close(&self, thread: &mut Thread, output_tokens: Option<u64>) {
        let found = self
            .message
            .and_then(|id| thread.messages.iter_mut().find(|m| m.id == id));
        if let Some(message) = found {
            let timing = message.timing.get_or_insert_with(|| self.timing());
            timing.finished = Some(a206_core::now_millis());
            timing.output_tokens = output_tokens;
        }
    }
}
/// Why a gateway command failed. Validation reasons are static so clients can
/// match the variant; every wrapped failure keeps its cause in `source()`.
#[derive(Debug, thiserror::Error)]
pub enum GatewayError {
    /// The command would write files a sealed environment cannot seal yet
    /// (ENV-004).
    #[error(
        "{0} is not available in a sealed environment yet: it would write files the environment cannot seal"
    )]
    Sealed(&'static str),
    /// The sealed environment locked: this gateway answers nothing more
    /// while it stops (ENV-022).
    #[error("the environment is locked")]
    EnvironmentLocked,
    /// The command failed validation.
    #[error("{0}")]
    Invalid(&'static str),
    /// A referenced thread, project, provider or transfer does not exist.
    #[error("{0}")]
    NotFound(&'static str),
    /// The command conflicts with current state; refresh and retry.
    #[error("{0}")]
    Conflict(&'static str),
    /// The catalog listing a model the command needs has expired; a refresh
    /// lists it again. Kept apart from other conflicts so work held back
    /// by it waits for the refresh rather than for the user.
    #[error("the catalog listing this model has expired; refresh the provider")]
    CatalogExpired,
    /// The conversation already has a run.
    #[error("thread is already running")]
    Busy,
    /// The conversation is being compacted.
    #[error("the conversation is being compacted; send again once it finishes")]
    Compacting,
    /// A ticket's message was refused at admission because the ticket
    /// changed since it was prepared.
    #[error("{0}")]
    TicketMoved(&'static str),
    /// Policy or the thread's grants forbid the command.
    #[error("{0}")]
    Denied(&'static str),
    /// The conversation's agent cannot converse now: deleted, disabled or
    /// no longer staffed on its project.
    #[error("{0}")]
    AgentUnavailable(&'static str),
    /// An agent named, as a ticket's new owner, an agent its definition
    /// does not route work to (AGT-050, AGT-052): `routes` and `reviewers`
    /// are what it may name besides the ticket's requester and the user.
    #[error(
        "agent {agent} hands work only to its routes ({}), its reviewers ({}), the ticket's requester and the user, not to {to}; the user may add {to} to its routes, or assign the ticket",
        list_or_none(routes),
        list_or_none(reviewers)
    )]
    NotRouted {
        agent: String,
        to: String,
        routes: Vec<String>,
        reviewers: Vec<String>,
    },
    #[error("gateway is stopping; start it again before submitting work")]
    Draining,
    #[error(
        "this preview reached its history capacity; export the state directory before continuing in a new profile"
    )]
    HistoryFull,
    #[error("{lock} lock poisoned")]
    Poisoned { lock: &'static str },
    #[error("operation completed but its receipt could not be persisted")]
    Receipt(#[source] StoreError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Setting(#[from] a206_core::app::SettingError),
    #[error(transparent)]
    Joshua(#[from] crate::joshua::JoshuaError),
    #[error(transparent)]
    Hub(#[from] crate::hub::HubError),
    #[error(transparent)]
    OpenFace(#[from] crate::openface::OpenFaceError),
    #[error(transparent)]
    Torrent(#[from] crate::torrent::TorrentError),
    #[error(transparent)]
    Provider(#[from] provider::ProviderError),
    #[error(transparent)]
    Endpoint(#[from] provider::EndpointError),
    #[error("the IRC server is not allowed")]
    IrcServer(#[source] a206_core::messengers::IrcServerError),
    #[error("the signal-cli daemon endpoint is not allowed")]
    SignalDaemon(#[source] a206_core::messengers::SignalDaemonError),
    #[error(transparent)]
    Presets(#[from] provider::PresetError),
    #[error(transparent)]
    Messenger(#[from] crate::messengers::MessengerError),
    #[error(transparent)]
    Backend(#[from] crate::backends::BackendError),
    #[error(transparent)]
    Process(#[from] crate::process::ProcessError),
    #[error(transparent)]
    Download(#[from] crate::network::DownloadError),
    #[error(transparent)]
    Extension(#[from] crate::extension_host::ExtensionError),
    #[error(transparent)]
    Mcp(#[from] a206_mcp::McpError),
    #[error(transparent)]
    Skill(#[from] a206_skills::SkillError),
    #[error(transparent)]
    Profile(#[from] crate::agent_profiles::ProfileError),
    #[error(transparent)]
    Team(#[from] crate::agent_teams::TeamError),
    #[error(transparent)]
    Agent(#[from] crate::agents::AgentError),
    #[error(transparent)]
    ImportReader(#[from] crate::imports::ReaderError),
    #[error(transparent)]
    OutputRules(#[from] a206_output_rules::RulesError),
    #[error(transparent)]
    Prompt(#[from] crate::prompt_tool::PromptError),
    #[error(transparent)]
    FolderRequest(#[from] crate::folder_tool::FolderRequestError),
    #[error(transparent)]
    Folder(#[from] crate::folders::FolderError),
    #[error(transparent)]
    Trust(#[from] trust::TrustError),
    #[error(transparent)]
    Programs(#[from] crate::exec_tool::programs::ProgramsError),
    #[error(transparent)]
    Browse(#[from] browse::BrowseError),
    #[error(transparent)]
    Schedule(#[from] crate::schedule::ScheduleError),
    #[error(transparent)]
    Graph(#[from] crate::graph::GraphError),
    #[error("HEARTBEAT.md could not be read")]
    Heartbeat(#[source] crate::instructions::InstructionError),
    #[error("the project's SOUL.md and IDENTITY.md could not be offered as a personality")]
    Personality(#[source] crate::instructions::InstructionError),
    #[error(transparent)]
    Search(#[from] a206_core::SearchError),
    #[error(transparent)]
    Image(#[from] crate::images::ImageError),
    #[error(transparent)]
    Attach(#[from] crate::attach::AttachError),
    #[error(transparent)]
    Frame(#[from] transport::FrameError),
    #[error(transparent)]
    Run(#[from] run::RunError),
    #[error(transparent)]
    Compaction(#[from] compaction::CompactionError),
    #[error("state could not be encoded")]
    Encode(#[from] rmp_serde::encode::Error),
    #[error("settings could not be encoded")]
    EncodeSettings(#[source] toml::ser::Error),
    #[error("could not write settings.toml")]
    WriteSettings(#[source] std::io::Error),
    #[error("could not record the stop request")]
    MarkStopped(#[source] std::io::Error),
    #[error("gateway cleanup timed out; service remains running")]
    ShutdownTimeout(#[source] tokio::time::error::Elapsed),
    #[error("workspace is missing or unreadable")]
    Workspace(#[source] std::io::Error),
    #[error("document is missing or outside the project")]
    Document(#[source] std::io::Error),
    #[error("this viewer supports UTF-8 text and Markdown")]
    NotText(#[source] std::io::Error),
    #[error(transparent)]
    Files(a206_extensions::abi::HostFailure),
    #[error("invalid download URL")]
    DownloadUrl(#[source] url::ParseError),
    #[error("could not prepare the download directory")]
    DownloadDirectory(#[source] std::io::Error),
    #[error("could not write the partial download")]
    Partial(#[source] std::io::Error),
    #[error("could not publish the download")]
    Publish(#[source] std::io::Error),
    #[error("download cancelled")]
    DownloadCancelled,
    #[error("download paused")]
    DownloadPaused,
    #[error("download integrity check failed")]
    Integrity,
    #[error("the model's tokenizer.json is over the {limit}-byte limit")]
    TokenizerTooLarge { limit: u64 },
    #[error("download length mismatch: expected {expected} bytes, received {received}")]
    Length { expected: u64, received: u64 },
    #[error("gateway task failed")]
    Task(#[from] tokio::task::JoinError),
    #[error("gateway request limiter closed")]
    Limiter(#[source] tokio::sync::AcquireError),
    #[error("project skill filesystem operation timed out")]
    ProjectSkillTimeout,
    #[error("reply channel closed")]
    ReplyChannel,
    #[error("the web search services cannot be saved")]
    SearchServices(#[from] a206_core::web_search::SearchConfigError),
    #[error(transparent)]
    ThreadAnnotation(#[from] a206_core::ThreadAnnotationError),
}
/// The folder `folder` in local `models_dir`, created if missing. It must be
/// a real directory: a symlink planted there by another user of a shared
/// models directory could otherwise send the download anywhere.
fn model_folder(models_dir: &Path, folder: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(models_dir).map_err(GatewayError::DownloadDirectory)?;
    let dir = models_dir.join(folder);
    match std::fs::create_dir(&dir) {
        Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
            return Err(GatewayError::DownloadDirectory(error));
        }
        _ => {}
    }
    let meta = std::fs::symlink_metadata(&dir).map_err(GatewayError::DownloadDirectory)?;
    check(
        meta.is_dir() && !meta.file_type().is_symlink(),
        GatewayError::Invalid(
            "the model's folder in the models directory is not a plain directory",
        ),
    )?;
    Ok(dir)
}

/// Download a Hub model's tokenizer beside it, unless one is already there.
/// Locally it lands in `target_dir`, the model's folder; for an SSH instance
/// it is staged in `target_dir` and uploaded into the model's `folder`.
async fn fetch_tokenizer(
    tokenizer: &crate::hub::HubTokenizer,
    target_dir: &Path,
    remote: Option<&(String, String)>,
    folder: &str,
) -> Result<()> {
    use std::io::Write as _;
    let name = crate::joshua::TOKENIZER_FILE;
    let limit = crate::hub::MAX_TOKENIZER_BYTES;
    if remote.is_none() && target_dir.join(name).exists() {
        return Ok(());
    }
    check(
        tokenizer.size_bytes <= limit,
        GatewayError::TokenizerTooLarge { limit },
    )?;
    let response = crate::network::public_get(&tokenizer.download_url).await?;
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(crate::network::transport)?;
        check(
            (bytes.len() + chunk.len()) as u64 <= limit,
            GatewayError::TokenizerTooLarge { limit },
        )?;
        bytes.extend_from_slice(&chunk);
    }
    check(tokenizer.digest.matches(&bytes), GatewayError::Integrity)?;
    let mut staged = tempfile::Builder::new()
        .prefix(".a206-tokenizer.")
        .tempfile_in(target_dir)
        .map_err(GatewayError::Partial)?;
    staged.write_all(&bytes).map_err(GatewayError::Partial)?;
    staged.as_file().sync_all().map_err(GatewayError::Partial)?;
    match remote {
        None => match staged.persist_noclobber(target_dir.join(name)) {
            // Another download of the same model got there first.
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            Err(error) => Err(GatewayError::Publish(error.error)),
            Ok(_) => Ok(()),
        },
        Some((endpoint, models_dir)) => {
            crate::joshua::upload_verified_file_to_ssh(
                endpoint,
                models_dir,
                folder,
                name,
                staged.path(),
            )
            .await?;
            Ok(())
        }
    }
}

/// A list of agent ids as an error names them.
fn list_or_none(ids: &[String]) -> String {
    if ids.is_empty() {
        "none".to_owned()
    } else {
        ids.join(", ")
    }
}

impl crate::error::Classified for GatewayError {
    fn kind(&self) -> Option<ErrorKind> {
        use crate::error::classify;
        Some(match self {
            Self::Sealed(_) | Self::EnvironmentLocked => ErrorKind::Unavailable,
            Self::Invalid(_)
            | Self::DownloadUrl(_)
            | Self::Search(_)
            | Self::IrcServer(_)
            | Self::SignalDaemon(_)
            | Self::SearchServices(_)
            | Self::ThreadAnnotation(_) => ErrorKind::InvalidRequest,
            Self::NotFound(_) => ErrorKind::NotFound,
            Self::Conflict(_)
            | Self::CatalogExpired
            | Self::Busy
            | Self::Compacting
            | Self::TicketMoved(_) => ErrorKind::Conflict,
            Self::Denied(_) | Self::AgentUnavailable(_) | Self::NotRouted { .. } => {
                ErrorKind::PermissionDenied
            }
            Self::Draining | Self::ReplyChannel => ErrorKind::Unavailable,
            Self::HistoryFull
            | Self::WriteSettings(_)
            | Self::MarkStopped(_)
            | Self::DownloadDirectory(_)
            | Self::Partial(_) => ErrorKind::Storage,
            Self::Poisoned { .. }
            | Self::Encode(_)
            | Self::EncodeSettings(_)
            | Self::Task(_)
            | Self::Limiter(_) => ErrorKind::Internal,
            Self::ShutdownTimeout(_) | Self::ProjectSkillTimeout => ErrorKind::Timeout,
            Self::DownloadCancelled | Self::DownloadPaused => ErrorKind::Cancelled,
            Self::Integrity | Self::Length { .. } | Self::TokenizerTooLarge { .. } => {
                ErrorKind::Provider
            }
            // `transparent` hides these from the chain, so classify them here.
            Self::Store(error) => return classify(error),
            Self::Setting(error) => return classify(error),
            Self::Joshua(error) => return classify(error),
            Self::Hub(error) => return classify(error),
            Self::OpenFace(error) => return classify(error),
            Self::Torrent(error) => return classify(error),
            Self::Provider(error) => return classify(error),
            Self::Endpoint(error) => return classify(error),
            Self::Presets(error) => return classify(error),
            Self::Messenger(error) => return classify(error),
            Self::Backend(error) => return classify(error),
            Self::Process(error) => return classify(error),
            Self::Download(error) => return classify(error),
            Self::Extension(error) => return classify(error),
            Self::Mcp(error) => return classify(error),
            Self::Skill(error) => return classify(error),
            Self::Profile(error) => return classify(error),
            Self::Team(error) => return classify(error),
            Self::Agent(error) => return classify(error),
            Self::ImportReader(error) => return classify(error),
            Self::OutputRules(error) => return classify(error),
            Self::Prompt(error) => return classify(error),
            Self::FolderRequest(error) => return classify(error),
            Self::Folder(error) => return classify(error),
            Self::Trust(error) => return classify(error),
            Self::Programs(error) => return classify(error),
            Self::Browse(error) => return classify(error),
            Self::Schedule(error) => return classify(error),
            Self::Graph(error) => return classify(error),
            Self::Heartbeat(error) => return classify(error),
            Self::Personality(error) => return classify(error),
            Self::Frame(error) => return classify(error),
            Self::Run(error) => return classify(error),
            Self::Compaction(error) => return classify(error),
            Self::Image(error) => return classify(error),
            Self::Attach(error) => return classify(error),
            Self::Files(error) => return classify(error),
            // The cause's own kind (missing, denied, invalid data) is the useful one.
            Self::Receipt(_)
            | Self::Workspace(_)
            | Self::Document(_)
            | Self::NotText(_)
            | Self::Publish(_) => return None,
        })
    }
}
type Result<T, E = GatewayError> = std::result::Result<T, E>;
/// The mode prompt, followed by the instructions of the agent profile the
/// conversation was started from and what it is told of its team.
fn with_profile(prompt: String, thread: &Thread) -> String {
    let mut prompt = match thread
        .profile
        .as_deref()
        .filter(|p| !p.instructions.is_empty())
    {
        Some(profile) => format!(
            "{prompt}\n\n## Agent profile: {}\n\n{}",
            profile.name, profile.instructions
        ),
        None => prompt,
    };
    if let Some(team) = &thread.team {
        prompt = format!("{prompt}\n\n{}", team.prompt().trim_end());
    }
    if let Some(agent) = thread.agent.as_ref().or(thread.works_as.as_ref()) {
        prompt = format!("{prompt}\n\n{}", agent.prompt().trim_end());
    }
    prompt
}
/// Give `thread` `model`. A different model reads none of the old one's
/// settings or counts: its effort and context usage are cleared, while
/// the transcript and lifetime usage stay.
fn switch_model(thread: &mut Thread, model: Option<a206_core::ModelKey>) {
    if thread.model != model {
        thread.effort = None;
        thread.usage = None;
        thread.run_usage = None;
    }
    thread.model = model;
}
/// The Web grant a new conversation in `mode` starts with: Web when the
/// mode's defaults, as the user set them, include it (D-24).
pub(crate) fn web_default(settings: &a206_core::Settings, mode: Mode) -> BTreeSet<Capability> {
    settings
        .default_capabilities_for(mode)
        .into_iter()
        .filter(|c| *c == Capability::Web)
        .collect()
}

fn poisoned<T>(lock: &'static str) -> impl FnOnce(T) -> GatewayError {
    move |_| GatewayError::Poisoned { lock }
}
#[derive(Default)]
struct Admission {
    /// Graceful drain requested by the user (`Command::Drain`).
    draining: bool,
    /// Hard shutdown in progress or committed (`Command::Shutdown`).
    shutting_down: bool,
    active: usize,
    /// In-flight background turns and outbound deliveries (scheduled jobs and
    /// messenger replies) that graceful restart waits for.
    background: usize,
}
impl Admission {
    fn closed(&self) -> bool {
        self.draining || self.shutting_down
    }
}
/// Tracks one in-flight background job or messenger turn (including outbound
/// reply delivery) so graceful drain-and-restart waits for it to finish.
pub(super) struct BackgroundWork(Arc<Mutex<Admission>>);
impl BackgroundWork {
    pub(super) fn fork(&self) -> Result<Self> {
        let mut admission = self.0.lock().map_err(poisoned("gateway admission"))?;
        admission.background += 1;
        Ok(Self(self.0.clone()))
    }
}
impl Drop for BackgroundWork {
    fn drop(&mut self) {
        if let Ok(mut admission) = self.0.lock() {
            admission.background = admission.background.saturating_sub(1);
        }
    }
}
struct ActiveRequest(Arc<Mutex<Admission>>);
impl Drop for ActiveRequest {
    fn drop(&mut self) {
        if let Ok(mut admission) = self.0.lock() {
            admission.active -= 1;
        }
    }
}
struct DrainAttempt {
    admission: Arc<Mutex<Admission>>,
    committed: bool,
}
/// Dropping a freshly committed acknowledgement also completes shutdown when
/// its client disconnects or the writer cannot deliver earlier queued replies.
struct StopAfterReply(Option<tokio_util::sync::CancellationToken>);
impl Drop for StopAfterReply {
    fn drop(&mut self) {
        if let Some(stop) = &self.0 {
            stop.cancel();
        }
    }
}
impl DrainAttempt {
    fn begin(admission: &Arc<Mutex<Admission>>) -> Result<Self> {
        let mut state = admission.lock().map_err(poisoned("gateway admission"))?;
        check(
            !state.shutting_down,
            GatewayError::Conflict("gateway shutdown is already complete"),
        )?;
        state.shutting_down = true;
        Ok(Self {
            admission: admission.clone(),
            committed: false,
        })
    }
}
impl Drop for DrainAttempt {
    fn drop(&mut self) {
        if !self.committed
            && let Ok(mut admission) = self.admission.lock()
        {
            admission.shutting_down = false;
        }
    }
}
#[derive(Clone)]
pub struct Gateway {
    admission: Arc<Mutex<Admission>>,
    /// This gateway's own id (GW-024); `None` when it could not be read or
    /// saved, which clients treat as a gateway they cannot confirm.
    identity: Option<uuid::Uuid>,
    shutdown_committed: Arc<tokio::sync::Mutex<bool>>,
    started: std::time::Instant,
    stop: tokio_util::sync::CancellationToken,
    joshua: Arc<tokio::sync::Mutex<crate::joshua::Manager>>,
    /// One lock per Joshua instance, held across a whole start, stop or
    /// restart, so a Stop cannot slip between a restart's stop and start.
    joshua_lifecycle: Arc<Mutex<std::collections::HashMap<Id, Arc<tokio::sync::Mutex<()>>>>>,
    store: Arc<Mutex<Store>>,
    /// Image bytes of messages, kept outside the snapshot.
    images: crate::images::Images,
    /// Digests of images staged and not yet sent, oldest first.
    staged: Arc<Mutex<std::collections::VecDeque<String>>>,
    extensions: crate::extension_host::ExtensionHost,
    hooks: Arc<dyn hooks::HookRunner>,
    downloads: Arc<Mutex<BTreeMap<Id, tokio_util::sync::CancellationToken>>>,
    running: Arc<Mutex<BTreeMap<Id, tokio_util::sync::CancellationToken>>>,
    /// The user message that started each conversation's latest run;
    /// changed under the store lock.
    origins: Arc<Mutex<BTreeMap<Id, Id>>>,
    /// Credential-shaped values removed from each run's tool results, held
    /// for that run only (AUTH-099).
    held: held::HeldValues,
    work_starts: Arc<Mutex<BTreeSet<Id>>>,
    /// Native runs taking `Steer` messages; changed under the store lock.
    accepting: Arc<Mutex<BTreeSet<Id>>>,
    /// Bumped whenever a conversation is paused or resumed, so paused runs
    /// look again.
    pauses: Arc<tokio::sync::watch::Sender<u64>>,
    /// Held only in memory: a restart needs a fresh pairing from the user.
    pairing: Arc<Mutex<Option<Paired>>>,
    /// This gateway serves a sealed environment (ENV-003).
    sealed: bool,
    /// Its environment locked: every command but the shutdown that
    /// follows is refused, reads included (ENV-022).
    locked: Arc<std::sync::atomic::AtomicBool>,
    /// Orders PairBroker commands, so a slow older verification never
    /// replaces a newer pairing.
    pair_requests: Arc<std::sync::atomic::AtomicU64>,
    /// Last automatic catalog attempt per provider, reset by a new pairing.
    refreshed: Arc<Mutex<BTreeMap<Id, u64>>>,
    paired: Arc<tokio::sync::Notify>,
    tool_hosts: Arc<Vec<Arc<dyn crate::tools::ToolHost>>>,
    /// How model requests are retried.
    retry: crate::retry::RetryPolicy,
    /// Runs waiting for the user, by approval ID. Only `ResolveApproval` answers them.
    approvals: Arc<Mutex<BTreeMap<Id, run::Waiter>>>,
    /// Questions `ask_user` calls are waiting on. Only `AnswerPrompt` answers them.
    prompts: Arc<crate::prompt_tool::Prompts>,
    /// Folder requests waiting for the user (FILE-020).
    folder_requests: Arc<crate::folder_tool::FolderRequests>,
    /// Bumped whenever a tool permission, grant or mode changes, so running
    /// tool calls and approval waits re-check their authority at once.
    policy: Arc<tokio::sync::watch::Sender<u64>>,
    /// Counts pairings, so messengers waiting for the vault wake on a new one.
    pairings: tokio::sync::watch::Sender<u64>,
    /// What the messenger supervisor should run.
    messengers: tokio::sync::watch::Sender<Vec<crate::messengers::Desired>>,
    /// Messengers the user disconnected; they connect again only on request.
    messengers_stopped: Arc<Mutex<BTreeSet<String>>>,
    /// Running IRC and Signal sessions `send_message` posts through, by
    /// messenger name.
    posters: tokio::sync::watch::Sender<BTreeMap<String, crate::messengers::Poster>>,
    mcp: McpClient,
    /// This gateway's subagent tools and the hosts their subagents run with.
    delegation: delegation::Binding,
    /// Runs the subagent tools reserved before starting them, by subagent.
    reserved: delegation::Reserved,
    /// Wakes the scheduler when a job is added or changed.
    jobs_changed: Arc<tokio::sync::Notify>,
    /// While more clock triggers were due than one pass fires: the time
    /// before which no further pass fires any, and when the spread's first
    /// pass looked (TRG-013); zeros when none waits.
    triggers_spread: Arc<Mutex<(u64, u64)>>,
    /// The send-message firing that has claimed each conversation, with the
    /// chain its run carries into the ticket changes it makes (TRG-041).
    run_chains: Arc<Mutex<std::collections::HashMap<Id, triggers::RunClaim>>>,
    /// Wakes the ticket supervisor: a ticket, a staffing record, an agent
    /// or a ticket run changed.
    tickets_changed: Arc<tokio::sync::Notify>,
    /// Tickets whose run task is under way, from the start until its send
    /// returned and anything it reported is recorded, with the run it was
    /// admitted as, once it was.
    ticket_runs: Arc<Mutex<BTreeMap<Id, Option<ticket_work::AdmittedRun>>>>,
    /// Tickets an agent's latest run opened, by the agent's conversation:
    /// the run, by its first message, and how many (TKT-061). Kept after
    /// the run ends, so helpers it left running count against it. Changed
    /// under the state lock.
    opened_in_run: Arc<Mutex<BTreeMap<Id, (Id, u32)>>>,
    /// The run that last moved each ticket from its own conversation and
    /// went on, a run the gateway started or one the user did: a later
    /// move from elsewhere stops it, and no run after it. Changed under
    /// the state lock.
    moved_by_run: Arc<Mutex<BTreeMap<Id, ticket_work::AdmittedRun>>>,
    /// Lets a test act between a brief's refusal for compaction and its
    /// retry.
    #[cfg(test)]
    compaction_pause: Arc<ticket_work::CompactionPause>,
    import_reviews: Arc<Mutex<std::collections::VecDeque<a206_core::imports::Review>>>,
    /// Bounds blocking scans and reads of project skill folders.
    project_skill_io: Arc<tokio::sync::Semaphore>,
    /// Lends whose outcome is not known yet, by ticket: while any is, a
    /// closure of that ticket cannot be confirmed and it cannot reopen.
    lends: lending::InFlight,
    /// In-memory sandboxed vendor sign-in sessions for configured ACP agents.
    backend_logins: Arc<Mutex<BackendLogins>>,
    /// In-memory resume specifications for active and paused downloads.
    download_resume: Arc<Mutex<BTreeMap<Id, model_downloads::DownloadResumeSpec>>>,
    /// Per-download worker ownership & completion handles to serialize Pause/Resume/Cancel.
    download_workers: Arc<Mutex<BTreeMap<Id, model_downloads::ActiveDownloadWorker>>>,
    /// Lazy BitTorrent P2P transfer manager for OpenFace model downloads.
    torrents: Arc<crate::torrent::TorrentManager>,
}

/// Retention window for completed ACP agent sign-in sessions.
const BACKEND_LOGIN_RETENTION: std::time::Duration = std::time::Duration::from_secs(300);
/// Maximum retained completed sign-in sessions in memory.
const MAX_RETAINED_BACKEND_LOGINS: usize = 16;

#[derive(Default)]
struct BackendLogins {
    sessions: BTreeMap<Id, Arc<crate::backends::LoginSession>>,
    /// Agents whose sandboxed login process is currently starting; overlapping
    /// callers await the same startup instead of launching a duplicate process.
    starting: BTreeMap<String, Arc<tokio::sync::Notify>>,
}

struct BackendLoginReservation {
    logins: Arc<Mutex<BackendLogins>>,
    agent: String,
    notify: Arc<tokio::sync::Notify>,
}

impl Drop for BackendLoginReservation {
    fn drop(&mut self) {
        if let Ok(mut logins) = self.logins.lock() {
            logins.starting.remove(&self.agent);
        }
        self.notify.notify_waiters();
    }
}

impl BackendLogins {
    fn prune_expired(&mut self) {
        let now = std::time::Instant::now();
        self.sessions.retain(|_, session| {
            session.is_running()
                || session.finished_at().is_none_or(|ended| {
                    now.saturating_duration_since(ended) < BACKEND_LOGIN_RETENTION
                })
        });
        let finished_count = self.sessions.values().filter(|s| !s.is_running()).count();
        if finished_count > MAX_RETAINED_BACKEND_LOGINS {
            let mut finished: Vec<(Id, std::time::Instant)> = self
                .sessions
                .iter()
                .filter_map(|(&id, s)| {
                    (!s.is_running()).then_some(s.finished_at().map(|t| (id, t)))?
                })
                .collect();
            finished.sort_by_key(|(_, ended)| *ended);
            let drop_count = finished.len().saturating_sub(MAX_RETAINED_BACKEND_LOGINS);
            for (id, _) in finished.into_iter().take(drop_count) {
                self.sessions.remove(&id);
            }
        }
    }

    fn running_for(&self, agent: &str) -> Option<Arc<crate::backends::LoginSession>> {
        self.sessions
            .values()
            .find(|session| session.is_running() && session.agent() == agent)
            .cloned()
    }

    fn cancel_all(&self) {
        for session in self.sessions.values() {
            session.cancel();
        }
    }
}
/// The broker pairing this gateway holds, with the connection that anchors it.
/// Checks the keys outside tools present to an exposed Joshua (INT-113)
/// with the vault broker, through whatever pairing the gateway holds when
/// each request arrives. The credential's value stays in the broker.
#[cfg(unix)]
struct VaultKeyCheck {
    root: std::path::PathBuf,
    pairing: Arc<Mutex<Option<Paired>>>,
    credential: String,
    destination: String,
}

#[cfg(unix)]
impl a206_joshua::KeyCheck for VaultKeyCheck {
    fn check(
        &self,
        presented: zeroize::Zeroizing<String>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = a206_joshua::KeyVerdict> + Send>> {
        let pairing = self
            .pairing
            .lock()
            .ok()
            .and_then(|paired| paired.as_ref().map(|paired| paired.pairing.clone()));
        let root = self.root.clone();
        let credential = self.credential.clone();
        let destination = self.destination.clone();
        Box::pin(async move {
            match provider::check_inbound(
                &root,
                pairing.as_ref(),
                credential,
                destination,
                presented,
            )
            .await
            {
                Ok(true) => a206_joshua::KeyVerdict::Accepted,
                Ok(false) => a206_joshua::KeyVerdict::Refused,
                Err(err) => {
                    crate::error::handle("check_joshua_outside_key", &err);
                    a206_joshua::KeyVerdict::Unavailable
                }
            }
        })
    }
}

struct Paired {
    pairing: BrokerPairing,
    _anchor: provider::PairingAnchor,
    order: u64,
}
/// Minimum seconds between automatic refreshes of one stale catalog.
const REFRESH_RETRY: u64 = 300;
/// Seconds before a catalog's `expires_at` when background refresh renews it
/// proactively, exceeding the 60-second poll interval so catalogs do not
/// expire between ticks.
const REFRESH_LEAD: u64 = 120;
/// What the request journal keeps of a command: an installed module is
/// recorded by its SHA-256 rather than copied, which still tells a retry
/// apart from a different request reusing its id.
/// Store an image and record it as staged, removing the oldest staged images
/// no message refers to beyond [`crate::images::MAX_UNSENT`]. The staged list
/// stays locked from writing the file to recording it, so a concurrent
/// staging cannot remove a file this one has just confirmed; removal also
/// holds the store lock, as admitting a message does. Blocking.
fn stage_unsent(
    store: &Mutex<Store>,
    staged: &Mutex<std::collections::VecDeque<String>>,
    images: &crate::images::Images,
    name: &str,
    data: &[u8],
) -> Result<ImageAttachment> {
    let mut staged = staged.lock().map_err(poisoned("staged images"))?;
    let image = images.stage(name, data)?;
    let digest = image.digest.as_str();
    let store = store.lock().map_err(poisoned("state"))?;
    let referenced: BTreeSet<&str> = store
        .state
        .threads
        .iter()
        .flat_map(|t| &t.messages)
        .flat_map(|m| &m.images)
        .map(|i| i.digest.as_str())
        .collect();
    staged.retain(|d| d != digest && !referenced.contains(d.as_str()));
    if !referenced.contains(digest) {
        staged.push_back(digest.to_owned());
    }
    while staged.len() > crate::images::MAX_UNSENT {
        let Some(oldest) = staged.pop_front() else {
            break;
        };
        // A file left behind is removed at the next start.
        if let Err(error) = images.remove(&oldest) {
            tracing::warn!(
                error = &error as &dyn std::error::Error,
                "an unsent image was not removed"
            );
        }
    }
    Ok(image)
}
/// How many bytes of a snapshot the user's tickets may take: it still fits a
/// frame when the stored state is as large as it may be.
const USER_TICKETS: usize = 32 * 1024;

fn journal_form(command: &Command) -> std::borrow::Cow<'_, Command> {
    match command {
        Command::InstallExtension { manifest, module } => {
            std::borrow::Cow::Owned(Command::InstallExtension {
                manifest: manifest.clone(),
                module: Sha256::digest(module).to_vec(),
            })
        }
        Command::SaveAgentProfile {
            draft,
            expected_digest,
        } => {
            let mut draft = draft.clone();
            draft.instructions =
                crate::instructions::hex(&Sha256::digest(draft.instructions.as_bytes()));
            std::borrow::Cow::Owned(Command::SaveAgentProfile {
                draft,
                expected_digest: expected_digest.clone(),
            })
        }
        Command::SaveAgent {
            draft,
            expected_digest,
        } => {
            // Long free text is journaled by digest, as profile instructions are.
            let digest = |text: &str| crate::instructions::hex(&Sha256::digest(text.as_bytes()));
            let mut draft = draft.clone();
            draft.instructions = digest(&draft.instructions);
            draft.personality = draft.personality.as_deref().map(digest);
            draft.role = digest(&draft.role);
            std::borrow::Cow::Owned(Command::SaveAgent {
                draft,
                expected_digest: expected_digest.clone(),
            })
        }
        Command::SaveAgentTeam {
            draft,
            expected_digest,
        } => {
            let mut draft = draft.clone();
            draft.instructions =
                crate::instructions::hex(&Sha256::digest(draft.instructions.as_bytes()));
            std::borrow::Cow::Owned(Command::SaveAgentTeam {
                draft,
                expected_digest: expected_digest.clone(),
            })
        }
        // A brief is journaled by digest too.
        Command::OpenTicket { draft } => {
            let mut draft = draft.clone();
            draft.brief = crate::instructions::hex(&Sha256::digest(draft.brief.as_bytes()));
            std::borrow::Cow::Owned(Command::OpenTicket { draft })
        }
        Command::ChangeTicket {
            id,
            expected_revision,
            change: a206_core::TicketChange::Edit(edit),
        } => {
            let mut edit = edit.clone();
            edit.brief = crate::instructions::hex(&Sha256::digest(edit.brief.as_bytes()));
            std::borrow::Cow::Owned(Command::ChangeTicket {
                id: *id,
                expected_revision: *expected_revision,
                change: a206_core::TicketChange::Edit(edit),
            })
        }
        command => std::borrow::Cow::Borrowed(command),
    }
}

/// What a command would write beside the database, unsealed, if a sealed
/// environment ran it (ENV-004): agent, profile and team files, installed
/// extensions, downloads, local models, imports and coding backends' homes.
/// Sealing these is later work; until then the environment refuses them.
fn unsealed_writes(command: &Command) -> Option<&'static str> {
    Some(match command {
        Command::SaveAgent { .. }
        | Command::DeleteAgent { .. }
        | Command::PersonalityProposal { .. }
        | Command::ApplyMigration { .. }
        | Command::ConfirmMigration { .. } => "Saving agents",
        Command::SaveAgentProfile { .. } | Command::SaveAgentTeam { .. } => {
            "Saving agent profiles and teams"
        }
        Command::InstallExtension { .. }
        | Command::UninstallExtension { .. }
        | Command::InstallProposal { .. } => "Installing extensions",
        Command::Download { .. }
        | Command::DownloadHubModel { .. }
        | Command::DownloadModelFiles { .. }
        | Command::ResumeDownload { .. }
        | Command::ResumeDownloadGroup { .. } => "Downloading",
        Command::StartJoshua { .. }
        | Command::SaveJoshuaInstance { .. }
        | Command::DeleteJoshuaInstance { .. }
        | Command::StartJoshuaInstance { .. }
        | Command::InstallJoshua { .. }
        | Command::LoadJoshuaModel { .. }
        | Command::DeleteJoshuaModel { .. } => "Running local models",
        Command::PreviewImport { .. }
        | Command::PreviewSourceImport { .. }
        | Command::ApplyImport { .. } => "Importing",
        // Agent 206 itself keeps all it has in the sealed database; choosing
        // it is also how a conversation's tools are changed.
        Command::SetBackend {
            backend: CodingBackend::Native,
            ..
        } => return None,
        Command::SetBackend { .. }
        | Command::SetAcpAgent { .. }
        | Command::StartBackendLogin { .. }
        | Command::BackendLoginStatus { .. }
        | Command::SendBackendLoginInput { .. }
        | Command::CancelBackendLogin { .. } => "Using coding backends",
        _ => return None,
    })
}

/// Authorization check run under the store lock right before publishing a download.
type PublishRecheck<'a> = &'a (dyn Fn(&Store) -> Result<()> + Sync);

impl Gateway {
    pub fn open(root: &Path) -> Result<Self, StoreError> {
        Self::open_store(root, Store::open(root)?)
    }

    /// Open a sealed environment's gateway with its store key (ENV-003).
    pub fn open_sealed(root: &Path, key: &crate::store::StoreKey) -> Result<Self, StoreError> {
        Self::open_store(root, Store::open_sealed(root, key)?)
    }

    /// Keep a pairing the gateway already proved while it started, as a
    /// sealed environment's gateway does before it can open its state.
    pub fn adopt_pairing(
        &self,
        pairing: a206_core::BrokerPairing,
        anchor: provider::PairingAnchor,
    ) {
        let order = self
            .pair_requests
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // Nothing else has run yet, so the lock cannot be poisoned; if it
        // were, the value it guards is replaced whole.
        *self.pairing.lock().unwrap_or_else(|e| e.into_inner()) = Some(Paired {
            pairing,
            _anchor: anchor,
            order,
        });
        self.paired.notify_one();
        self.pairings
            .send_modify(|count| *count = count.wrapping_add(1));
    }

    fn open_store(root: &Path, mut store: Store) -> Result<Self, StoreError> {
        let sealed = store.sealer.is_some();
        let images = match &store.sealer {
            Some(sealer) => crate::images::Images::sealed(root, sealer.clone()),
            None => crate::images::Images::new(root),
        };
        // Images staged but never sent, and partial writes, are not kept
        // across a restart. A failure leaves unused files only.
        let referenced: BTreeSet<&str> = store
            .state
            .threads
            .iter()
            .flat_map(|t| &t.messages)
            .flat_map(|m| &m.images)
            .map(|i| i.digest.as_str())
            .collect();
        if let Err(error) = images.sweep(&referenced) {
            tracing::warn!(
                error = &error as &dyn std::error::Error,
                "unused images were not removed"
            );
        }
        // Messenger state is runtime state: nothing is connected yet.
        store.state.messengers =
            Self::messenger_statuses(&store.state.messengers, &store.state.settings.messengers)
                .into_iter()
                .map(|status| MessengerStatus {
                    state: MessengerState::Stopped,
                    account: None,
                    failure: None,
                    ..status
                })
                .collect();
        // Nobody has disconnected anything yet, so enabled entries run.
        let desired = store
            .state
            .settings
            .messengers
            .iter()
            .map(|config| crate::messengers::Desired {
                run: config.enabled,
                config: config.clone(),
            })
            .collect();
        // An agent conversation saved under an older rule keeps nothing its
        // agent no longer holds (D-14).
        let narrowed = staffing::narrow_agent_conversations(
            &mut store.state,
            &root.join(a206_core::agents::DIRECTORY),
        );
        if !narrowed.is_empty() {
            store.persist_all(
                narrowed
                    .into_iter()
                    .map(|id| EventKind::ThreadChanged { id })
                    .collect(),
            )?;
        }
        let store = Arc::new(Mutex::new(store));
        let extensions = crate::extension_host::ExtensionHost::new(store.clone(), root.to_owned());
        let hooks: Arc<dyn hooks::HookRunner> =
            Arc::new(hooks::ExtensionHookRunner(extensions.clone()));
        // Enabled, granted extension tools are offered by default; each
        // conversation still denies them until the user permits one.
        let extension_tools: Arc<dyn crate::tools::ToolHost> = Arc::new(
            crate::extension_tools::ExtensionToolHost::new(extensions.clone()),
        );
        // Proposing grants nothing; installing a proposal is a user operation.
        // A sealed environment keeps no package, so its agents prepare none.
        let propose_tools = (!sealed).then(|| {
            let host = crate::propose_tool::ProposeHost::new(extensions.clone());
            Arc::new(host) as Arc<dyn crate::tools::ToolHost>
        });
        // So are tools of enabled MCP servers the conversation may use. The
        // host holds only the MCP client, not this gateway.
        let pairing = Arc::new(Mutex::new(None));
        let mcp = McpClient::new(store.clone(), pairing.clone());
        let mcp_tools: Arc<dyn crate::tools::ToolHost> =
            Arc::new(crate::mcp_tools::McpToolHost::new(mcp.clone()));
        let prompts = Arc::new(crate::prompt_tool::Prompts::new(store.clone()));
        let folder_requests = Arc::new(crate::folder_tool::FolderRequests::new(store.clone()));
        // Approved skills; each conversation still denies the tools until the
        // user permits them.
        let skill_tools: Arc<dyn crate::tools::ToolHost> =
            Arc::new(crate::skill_tool::SkillToolHost::new(store.clone(), root));
        // Listing reads what the Extensions page shows and changes nothing.
        let list_tools: Arc<dyn crate::tools::ToolHost> = Arc::new(
            crate::extension_list_tool::ListHost::new(extensions.clone(), skill_tools.clone()),
        );
        let identity = match identity::identity(root) {
            Ok(id) => Some(id),
            Err(error) => {
                tracing::warn!(
                    error = &error as &dyn std::error::Error,
                    "this gateway has no id, so links to it cannot be confirmed"
                );
                None
            }
        };
        let mut tool_hosts: Vec<Arc<dyn crate::tools::ToolHost>> = vec![
            extension_tools,
            mcp_tools,
            Arc::new(crate::exec_tool::ExecHost::new(root)),
            Arc::new(crate::prompt_tool::PromptHost::new(prompts.clone())),
            Arc::new(crate::folder_tool::FolderRequestHost::new(
                folder_requests.clone(),
                crate::folders::Protected::new(root),
            )),
            skill_tools,
        ];
        tool_hosts.extend(propose_tools);
        tool_hosts.push(list_tools);
        let mut gateway = Self {
            sealed,
            locked: Arc::default(),
            admission: Arc::new(Mutex::new(Admission::default())),
            identity,
            shutdown_committed: Arc::new(tokio::sync::Mutex::new(false)),
            started: std::time::Instant::now(),
            stop: tokio_util::sync::CancellationToken::new(),
            joshua: Arc::new(tokio::sync::Mutex::new(crate::joshua::Manager::default())),
            joshua_lifecycle: Arc::default(),
            extensions,
            hooks,
            store,
            images,
            staged: Arc::default(),
            downloads: Arc::new(Mutex::new(BTreeMap::new())),
            running: Arc::new(Mutex::new(BTreeMap::new())),
            origins: Arc::default(),
            held: Default::default(),
            work_starts: Arc::default(),
            accepting: Arc::new(Mutex::new(BTreeSet::new())),
            pauses: Arc::new(tokio::sync::watch::Sender::new(0)),
            pairing,
            pair_requests: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            refreshed: Arc::new(Mutex::new(BTreeMap::new())),
            paired: Arc::new(tokio::sync::Notify::new()),
            retry: crate::retry::RetryPolicy::DEFAULT,
            tool_hosts: Arc::new(tool_hosts),
            approvals: Arc::new(Mutex::new(BTreeMap::new())),
            prompts,
            folder_requests,
            policy: Arc::new(tokio::sync::watch::Sender::new(0)),
            pairings: tokio::sync::watch::Sender::new(0),
            messengers: tokio::sync::watch::Sender::new(desired),
            messengers_stopped: Arc::new(Mutex::new(BTreeSet::new())),
            posters: tokio::sync::watch::Sender::new(BTreeMap::new()),
            mcp,
            delegation: Default::default(),
            reserved: Arc::default(),
            jobs_changed: Arc::default(),
            triggers_spread: Arc::default(),
            run_chains: Arc::default(),
            tickets_changed: Arc::default(),
            ticket_runs: Arc::default(),
            opened_in_run: Arc::default(),
            moved_by_run: Arc::default(),
            #[cfg(test)]
            compaction_pause: Arc::default(),
            import_reviews: Arc::default(),
            project_skill_io: Arc::new(tokio::sync::Semaphore::new(2)),
            lends: Arc::default(),
            backend_logins: Arc::default(),
            download_resume: Arc::new(Mutex::new(BTreeMap::new())),
            download_workers: Arc::new(Mutex::new(BTreeMap::new())),
            torrents: Arc::new(crate::torrent::TorrentManager::new(
                root.join("openface-torrents"),
            )),
        };
        // Schedule tools; each conversation still denies them until the user
        // permits them, and each new job waits for the user's approval.
        let schedule_tools = Arc::new(crate::schedule_tool::ScheduleHost::new(gateway.jobs()));
        Arc::make_mut(&mut gateway.tool_hosts).push(schedule_tools);
        // Sending to webhooks, denied in each conversation until the user
        // permits it, and then still approved by the user call by call.
        let message_tools = Arc::new(crate::message_tool::MessageHost::new(gateway.outbox()));
        Arc::make_mut(&mut gateway.tool_hosts).push(message_tools);
        // Pushing git branches, denied in each conversation until the user
        // permits it, and then still approved by the user call by call.
        let push_tools = Arc::new(crate::git_remote::RemoteHost::new(gateway.pushes()));
        Arc::make_mut(&mut gateway.tool_hosts).push(push_tools);
        // Reading pull requests, denied in each conversation until the user
        // permits it.
        let forge_tools = Arc::new(crate::forge::ForgeHost::new(gateway.pushes()));
        Arc::make_mut(&mut gateway.tool_hosts).push(forge_tools);
        // Web search is a tool of the bundled `agent206.web` extension,
        // which asks the gateway to search through its host call (D-24).
        gateway
            .extensions
            .set_searcher(Arc::new(gateway.searcher()));
        // The plan tool, denied in each conversation until the user permits it.
        let plan_tools = Arc::new(crate::plan_tool::PlanHost::new(gateway.plans()));
        Arc::make_mut(&mut gateway.tool_hosts).push(plan_tools);
        // The conversation's own status, denied in each conversation until
        // the user permits it.
        let status_tools = Arc::new(crate::status_tool::StatusHost::new(gateway.statuses()));
        Arc::make_mut(&mut gateway.tool_hosts).push(status_tools);
        // Credential lending, offered only to managers' conversations while
        // the user has a vault; each call asks until the user permits it.
        let credential_tools = Arc::new(crate::credential_tool::CredentialHost::new(
            gateway.lending(),
        ));
        Arc::make_mut(&mut gateway.tool_hosts).push(credential_tools);
        // Ticket tools, offered to every agent's conversation and allowed
        // unless the user sets them otherwise; each call is checked against
        // the agent's place on the ticket (TKT-060).
        let ticket_tools = Arc::new(crate::ticket_tool::TicketHost::new(gateway.ticket_desk()));
        Arc::make_mut(&mut gateway.tool_hosts).push(ticket_tools);
        // Trigger tools, offered to every agent's conversation; each add
        // still waits for the user's approval of that call (TRG-060).
        let trigger_tools = Arc::new(crate::trigger_tool::TriggerHost::new(
            gateway.trigger_desk(),
        ));
        Arc::make_mut(&mut gateway.tool_hosts).push(trigger_tools);
        // App tools: reading and opening pages, asking the user for changes,
        // and changing the user's own view with ChangeSettings (APP-001).
        let app_tools = Arc::new(crate::app_tool::AppHost::new(gateway.app_desk()));
        Arc::make_mut(&mut gateway.tool_hosts).push(app_tools);
        // Decision graph tools (GRF-050); `graph_run` itself is run by the
        // run engine, each step decided as a call of its own (GRF-021).
        let graph_tools = Arc::new(crate::graph_tool::GraphHost::new(gateway.graph_desk()));
        Arc::make_mut(&mut gateway.tool_hosts).push(graph_tools);
        // Observable gateway downloads and Hub discovery tools.
        let download_tools = Arc::new(crate::download_tool::DownloadHost::new(
            gateway.downloads_desk(),
        ));
        Arc::make_mut(&mut gateway.tool_hosts).push(download_tools);
        // Subagent tools; each conversation still denies them until the user
        // permits them, and they are offered only with subagent models.
        gateway.bind_delegation();
        Ok(gateway)
    }
    fn pairing(&self) -> Result<Option<BrokerPairing>> {
        Ok(self
            .pairing
            .lock()
            .map_err(poisoned("pairing"))?
            .as_ref()
            .map(|paired| paired.pairing.clone()))
    }
    /// Admit a new background job or messenger turn if the gateway is not
    /// draining or shutting down.
    pub(super) fn begin_background_work(&self) -> Result<Option<BackgroundWork>> {
        let mut admission = self
            .admission
            .lock()
            .map_err(poisoned("gateway admission"))?;
        if admission.closed() {
            return Ok(None);
        }
        admission.background += 1;
        Ok(Some(BackgroundWork(self.admission.clone())))
    }
    /// Track background work for a command that has already passed admission
    /// (such as a manual `RunJob`).
    pub(super) fn track_background_work(&self) -> Result<BackgroundWork> {
        let mut admission = self
            .admission
            .lock()
            .map_err(poisoned("gateway admission"))?;
        admission.background += 1;
        Ok(BackgroundWork(self.admission.clone()))
    }
    /// `id`'s run is over: it can no longer be cancelled, by its token or by
    /// the message that started it.
    /// Forget a run that ended; returns the message that started it.
    fn end_run(&self, id: Id) -> Result<Option<Id>> {
        self.running.lock().map_err(poisoned("run"))?.remove(&id);
        // Values held for the run go with it (AUTH-099).
        self.held.discard(id)?;
        let origin = self.origins.lock().map_err(poisoned("run"))?.remove(&id);
        // A run that moved its ticket and went on is no longer stopped by
        // a later move once it has ended: forget it.
        if let Some(origin) = origin {
            self.moved_by_run
                .lock()
                .map_err(poisoned("ticket runs"))?
                .retain(|_, run| run.conversation != id || run.origin != origin);
        }
        Ok(origin)
    }
    fn lock(&self) -> Result<MutexGuard<'_, Store>> {
        self.store.lock().map_err(poisoned("state"))
    }
    #[cfg(test)]
    pub(crate) fn store_for_test(&self) -> MutexGuard<'_, Store> {
        self.lock().unwrap()
    }
    /// Wakes the automatic catalog refresh when a new broker pairing arrives.
    pub(crate) fn paired_signal(&self) -> Arc<tokio::sync::Notify> {
        self.paired.clone()
    }
    /// Refresh each stale catalog not attempted within `REFRESH_RETRY`.
    /// Failed refreshes keep the expired cache and are recorded, not returned.
    pub async fn refresh_stale_catalogs(&self) -> Result<()> {
        if let Err(error) = self.sync_shared_providers().await {
            tracing::info!(
                error = &error as &dyn std::error::Error,
                "could not list the main profile's providers"
            );
        }
        let snapshot = self.snapshot()?;
        let now = provider::now();
        for config in snapshot.settings.providers {
            let fresh = snapshot
                .catalogs
                .iter()
                .any(|c| c.provider == config.id && !c.stale(now.saturating_add(REFRESH_LEAD)));
            let due = {
                let mut refreshed = self.refreshed.lock().map_err(poisoned("catalog refresh"))?;
                let due = !fresh
                    && refreshed
                        .get(&config.id)
                        .is_none_or(|last| now.saturating_sub(*last) >= REFRESH_RETRY);
                if due {
                    refreshed.insert(config.id, now);
                }
                due
            };
            if due {
                let reply = self
                    .request(Request {
                        id: Id::new_v4(),
                        body: Command::RefreshCatalog {
                            provider: config.id,
                        },
                    })
                    .await;
                if let Reply::Error(report) = reply.body {
                    let _provider = tracing::warn_span!("catalog", provider = %config.id).entered();
                    crate::error::record("refresh_catalog", &report);
                }
            }
        }
        Ok(())
    }
    /// In a sealed environment: replace the main profile's providers with
    /// those the main broker lists now, each marked shared (ENV-017). Their
    /// calls go through the main vault; their keys never come here.
    pub async fn sync_shared_providers(&self) -> Result<()> {
        if !self.sealed {
            return Ok(());
        }
        let root = self.lock()?.root.clone();
        let pairing = self.pairing()?;
        // Fails closed: what cannot be listed now is not offered (ENV-017).
        let (listed, failed) = match provider::shared_providers(&root, pairing.as_ref()).await {
            Ok(listed) => (listed, None),
            Err(error) => (vec![], Some(error)),
        };
        self.replace_shared_providers(listed)?;
        match failed {
            Some(error) => Err(error.into()),
            None => Ok(()),
        }
    }
    /// Replace the shared providers with `listed`, marked shared, leaving
    /// the environment's own as they are.
    fn replace_shared_providers(&self, listed: Vec<ProviderConfig>) -> Result<()> {
        let mut store = self.lock()?;
        let own: BTreeSet<Id> = (store.state.settings.providers.iter())
            .filter(|p| !p.shared)
            .map(|p| p.id)
            .collect();
        let listed: Vec<ProviderConfig> = listed
            .into_iter()
            .filter(|p| !own.contains(&p.id))
            .map(|p| ProviderConfig { shared: true, ..p })
            .collect();
        let current: Vec<ProviderConfig> = (store.state.settings.providers.iter())
            .filter(|p| p.shared)
            .cloned()
            .collect();
        if current == listed {
            return Ok(());
        }
        // A changed or removed provider's facts came from the old source,
        // and its runs stop: they hold its old definition.
        let gone: Vec<Id> = (current.iter())
            .filter(|p| !listed.contains(p))
            .map(|p| p.id)
            .collect();
        for id in &gone {
            self.cancel_runs_for_provider(&store, *id)?;
        }
        {
            let mut refreshed = self.refreshed.lock().map_err(poisoned("catalog refresh"))?;
            for id in &gone {
                refreshed.remove(id);
            }
        }
        store.state.catalogs.retain(|c| !gone.contains(&c.provider));
        store.state.settings.providers.retain(|p| !p.shared);
        store.state.settings.providers.extend(listed);
        store.persist(Some(EventKind::SettingsChanged))?;
        Ok(())
    }
    pub fn stop_signal(&self) -> tokio_util::sync::CancellationToken {
        self.stop.clone()
    }
    pub fn snapshot(&self) -> Result<Snapshot> {
        Ok(self.lock()?.state.clone())
    }
    /// The state with what clients show beside it.
    fn client_snapshot(&self) -> Result<Snapshot> {
        let store = self.lock()?;
        let user_tickets = store.tickets_for_user(USER_TICKETS)?;
        Ok(Snapshot {
            user_tickets,
            ..store.state.clone()
        })
    }
    fn clear_managed_joshua(&self) -> Result<()> {
        let mut store = self.lock()?;
        let Some(provider) = store.state.managed_joshua_provider else {
            return Ok(());
        };
        let running = self.running.lock().map_err(poisoned("run"))?;
        for thread in &store.state.threads {
            if thread
                .model
                .as_ref()
                .is_some_and(|key| key.provider == provider)
                && let Some(token) = running.get(&thread.id)
            {
                token.cancel();
            }
        }
        store.state.clear_managed_joshua();
        store.persist(Some(EventKind::SettingsChanged))?;
        Ok(())
    }

    fn read_log_tail(path: &Path) -> Option<String> {
        let text = std::fs::read_to_string(path).ok()?;
        let line = text
            .lines()
            .rev()
            .map(str::trim)
            .find(|line| !line.is_empty())?;
        const LIMIT: usize = 240;
        if line.len() <= LIMIT {
            Some(line.to_owned())
        } else {
            let end = line.floor_char_boundary(LIMIT);
            Some(format!("{}…", &line[..end]))
        }
    }

    fn cancel_runs_for_provider(&self, store: &Store, provider: Id) -> Result<()> {
        let running = self.running.lock().map_err(poisoned("run"))?;
        for thread in &store.state.threads {
            if thread
                .model
                .as_ref()
                .is_some_and(|key| key.provider == provider)
                && let Some(token) = running.get(&thread.id)
            {
                token.cancel();
            }
        }
        Ok(())
    }

    fn clear_joshua_instance_provider(&self, instance_id: Id) -> Result<()> {
        let mut store = self.lock()?;
        let provider = store
            .state
            .joshua_instances
            .iter()
            .find(|i| i.config.id == instance_id)
            .and_then(|i| i.provider_id);
        let Some(provider) = provider else {
            return Ok(());
        };
        self.cancel_runs_for_provider(&store, provider)?;
        store.state.clear_managed_joshua_provider(provider);
        store.persist(Some(EventKind::SettingsChanged))?;
        Ok(())
    }

    fn joshua_auth(
        &self,
        config: &JoshuaInstanceConfig,
    ) -> Result<Option<crate::joshua::client::JoshuaBrokerAuth>> {
        let Some(credential) = config
            .credential
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(None);
        };
        let root = self.lock()?.root.clone();
        let pairing = self.pairing()?;
        Ok(Some(crate::joshua::client::JoshuaBrokerAuth {
            credential: credential.to_owned(),
            root,
            pairing,
        }))
    }

    fn ensure_joshua_provider(&self, instance_id: Id) -> Result<Option<Id>> {
        let mut store = self.lock()?;
        let Some(idx) = store
            .state
            .joshua_instances
            .iter()
            .position(|i| i.config.id == instance_id)
        else {
            return Ok(None);
        };
        let config = store.state.joshua_instances[idx].config.clone();
        if !config.auto_register_provider {
            return Ok(store.state.joshua_instances[idx].provider_id);
        }
        let base_url = config.api_base_url();
        let existing_id = store.state.joshua_instances[idx].provider_id;
        let provider_id = if let Some(id) = existing_id
            && let Some(existing) = store
                .state
                .settings
                .providers
                .iter_mut()
                .find(|p| p.id == id)
        {
            existing.label = config.name;
            existing.base_url = base_url;
            existing.credential = config.credential;
            existing.api = ProviderApi::default();
            id
        } else {
            let id = Id::new_v4();
            store.state.settings.providers.push(ProviderConfig {
                id,
                label: config.name,
                base_url,
                credential: config.credential,
                api: ProviderApi::default(),
                shared: false,
            });
            store.state.joshua_instances[idx].provider_id = Some(id);
            id
        };
        store.state.settings.revision += 1;
        store.persist(Some(EventKind::SettingsChanged))?;
        Ok(Some(provider_id))
    }

    /// Clone the in-process dispatch handle for an embedded Joshua instance.
    async fn embedded_joshua(&self, instance_id: Id) -> Option<crate::joshua::EmbeddedHandle> {
        let manager = self.joshua.lock().await;
        manager.embedded_handle(instance_id)
    }

    /// Clone the in-process dispatch handle if `provider` is backed by an
    /// embedded Joshua instance in this gateway.
    ///
    /// Returns `Ok(None)` for non-embedded providers, `Ok(Some(handle))` when
    /// the embedded instance is running, and `Err(Unavailable)` when the
    /// embedded instance is stopped (so callers never fall back to TCP).
    pub(crate) async fn embedded_joshua_for_provider(
        &self,
        provider: Id,
    ) -> Result<Option<crate::joshua::EmbeddedHandle>> {
        let instance_id = self.lock()?.state.joshua_instances.iter().find_map(|i| {
            (i.config.embedded && i.provider_id == Some(provider)).then_some(i.config.id)
        });
        let Some(instance_id) = instance_id else {
            return Ok(None);
        };
        #[cfg(unix)]
        {
            let handle = self.embedded_joshua(instance_id).await.ok_or(
                provider::ProviderError::Embedded(a206_joshua::EmbeddedDispatchError::Stopped),
            )?;
            Ok(Some(handle))
        }
        #[cfg(not(unix))]
        {
            let _ = instance_id;
            Err(crate::joshua::JoshuaError::EmbeddedUnsupported.into())
        }
    }

    /// Build a typed Joshua management client: in-process for a running
    /// embedded instance, HTTP/brokered otherwise.
    async fn joshua_client(
        &self,
        config: &JoshuaInstanceConfig,
    ) -> Result<crate::joshua::client::JoshuaClient> {
        if config.embedded {
            #[cfg(unix)]
            {
                let handle = self.embedded_joshua(config.id).await.ok_or(
                    crate::joshua::JoshuaError::Api(
                        crate::joshua::client::JoshuaApiError::Embedded(
                            a206_joshua::EmbeddedDispatchError::Stopped,
                        ),
                    ),
                )?;
                return Ok(crate::joshua::client::JoshuaClient::embedded(handle));
            }
            #[cfg(not(unix))]
            {
                return Err(crate::joshua::JoshuaError::EmbeddedUnsupported.into());
            }
        }
        let auth = self.joshua_auth(config)?;
        crate::joshua::client::JoshuaClient::with_auth(config.base_endpoint(), auth)
            .map_err(|err| crate::joshua::JoshuaError::Api(err).into())
    }

    async fn refresh_provider_catalog_best_effort(&self, provider: Id) {
        let config = match self.lock() {
            Ok(store) => store
                .state
                .settings
                .providers
                .iter()
                .find(|p| p.id == provider)
                .cloned(),
            Err(_) => None,
        };
        let Some(config) = config else {
            return;
        };
        let root = match self.lock() {
            Ok(store) => store.root.clone(),
            Err(_) => return,
        };
        let pairing = match self.pairing() {
            Ok(p) => p,
            Err(_) => return,
        };
        let broker = provider::Broker {
            root: &root,
            pairing: pairing.as_ref(),
        };
        let Ok(embedded) = self.embedded_joshua_for_provider(provider).await else {
            return;
        };
        if let Ok(catalog) = provider::catalog_with(&config, broker, embedded.as_ref()).await
            && let Ok(mut store) = self.lock()
            && store.state.settings.providers.contains(&config)
        {
            store.state.catalogs.retain(|c| c.provider != provider);
            store.state.catalogs.push(catalog);
            if let Err(err) = store.persist(Some(EventKind::CatalogChanged { provider })) {
                crate::error::handle("refresh_joshua_catalog", &err);
            }
        }
    }

    async fn save_joshua_instance(&self, mut config: JoshuaInstanceConfig) -> Result<Reply> {
        config.name = config.name.trim().to_owned();
        config.models_dir = config.models_dir.trim().to_owned();
        config.credential = config
            .credential
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        if config.models_dir.is_empty() {
            config.models_dir = DEFAULT_JOSHUA_MODELS_DIR.to_owned();
        }
        crate::joshua::validate_instance_config(&config)?;
        // Check live process ownership (including Starting) before allowing endpoint edits.
        let owned_alive = {
            let mut manager = self.joshua.lock().await;
            manager.check_instance(config.id)?.is_some()
        };
        let mut store = self.lock()?;
        if !config.embedded
            && store.state.joshua_instances.iter().any(|i| {
                !i.config.embedded
                    && i.config.id != config.id
                    && i.config.local_port == config.local_port
            })
        {
            return Err(crate::joshua::JoshuaError::PortConflict {
                port: config.local_port,
            }
            .into());
        }
        let (mut state, provider_sync, was_auto_registered) = if let Some(existing) = store
            .state
            .joshua_instances
            .iter_mut()
            .find(|i| i.config.id == config.id)
        {
            // A client from before expert placement existed sends none; the
            // stored choice survives its edits. The current editor always
            // states a placement, so it can still go back to the default.
            // Likewise a client from before the full option list sends no
            // list at all (an empty one clears it). What is kept is checked
            // with the rest, against the host it will now run on, before
            // anything stored changes.
            let mut config = config.clone();
            if config.options.expert_placement.is_none() {
                config.options.expert_placement = existing.config.options.expert_placement.clone();
            }
            if config.options.flags.is_none() {
                config.options.flags = existing.config.options.flags.clone();
            }
            crate::joshua::validate_instance_config(&config)?;
            let active_owned = owned_alive
                || existing.run_state.is_managed_running()
                || matches!(existing.run_state, JoshuaRunState::Starting);
            if active_owned
                && (existing.config.host != config.host
                    || existing.config.embedded != config.embedded
                    || existing.config.local_port != config.local_port
                    || existing.config.models_dir != config.models_dir
                    || existing.config.credential != config.credential)
            {
                return Err(crate::joshua::JoshuaError::AlreadyRunning.into());
            }
            let prev_auto = existing.config.auto_register_provider;
            let folder_changed = existing.config.models_dir != config.models_dir
                || existing.config.host != config.host;
            if !crate::joshua::same_account(&existing.config.host, &config.host) {
                // What was installed and probed belongs to the old account.
                existing.installed_backends = None;
                existing.installed_version = None;
                existing.binary_path = None;
                existing.host_backends = None;
            }
            existing.config = config;
            if folder_changed {
                // Invalidate model rows from the previous folder or host so a
                // subsequent delete can never target a file in the new folder.
                existing.models = if matches!(existing.config.host, JoshuaHost::Local)
                    && let Ok(dir) =
                        crate::joshua::resolve_local_models_dir(&existing.config.models_dir)
                {
                    crate::joshua::scan_local_ggufs(&dir)
                } else {
                    Vec::new()
                };
            }
            let linked = existing.provider_id;
            (existing.clone(), linked, prev_auto)
        } else {
            let mut created = JoshuaInstanceState::new(config.clone());
            if matches!(created.config.host, JoshuaHost::Local)
                && let Ok(dir) = crate::joshua::resolve_local_models_dir(&created.config.models_dir)
            {
                created.models = crate::joshua::scan_local_ggufs(&dir);
            }
            store.state.joshua_instances.push(created.clone());
            (created, None, false)
        };
        // Keep the linked chat provider synchronized immediately on save:
        // - Turning `auto_register_provider` off retires the auto-created link.
        // - Endpoint/credential edits invalidate cached models in the same transaction
        //   while label-only edits retain the cached catalog.
        // - Enabling `auto_register_provider` registers a provider right away.
        let mut refresh_provider = None;
        let mut linked_synced = false;
        if was_auto_registered && !config.auto_register_provider {
            if let Some(provider_id) = provider_sync {
                self.cancel_runs_for_provider(&store, provider_id)?;
                store.state.clear_managed_joshua_provider(provider_id);
                state.provider_id = None;
                store.persist(Some(EventKind::SettingsChanged))?;
            }
        } else if let Some(provider_id) = provider_sync
            && let Some(provider) = store
                .state
                .settings
                .providers
                .iter_mut()
                .find(|p| p.id == provider_id)
        {
            linked_synced = true;
            let new_base_url = config.api_base_url();
            let endpoint_or_cred_changed =
                provider.base_url != new_base_url || provider.credential != config.credential;
            provider.label = config.name.clone();
            provider.base_url = new_base_url;
            provider.credential = config.credential.clone();
            if endpoint_or_cred_changed {
                self.cancel_runs_for_provider(&store, provider_id)?;
                store.state.catalogs.retain(|c| c.provider != provider_id);
            }
            store.state.settings.revision += 1;
            store.persist(Some(EventKind::SettingsChanged))?;
            if endpoint_or_cred_changed
                || !store
                    .state
                    .catalogs
                    .iter()
                    .any(|c| c.provider == provider_id)
            {
                refresh_provider = Some(provider_id);
            }
        }
        store.persist(Some(EventKind::JoshuaChanged { id: config.id }))?;
        drop(store);
        if config.auto_register_provider
            && !linked_synced
            && let Some(provider_id) = self.ensure_joshua_provider(config.id)?
        {
            state.provider_id = Some(provider_id);
            refresh_provider = Some(provider_id);
        }
        if let Some(provider_id) = refresh_provider {
            // Detached best-effort catalog refresh so saving an offline or
            // not-yet-started Joshua instance returns immediately.
            let gw = self.clone();
            drop(tokio::spawn(async move {
                gw.refresh_provider_catalog_best_effort(provider_id).await;
            }));
        }
        Ok(Reply::JoshuaInstance(Box::new(state)))
    }

    async fn delete_joshua_instance(&self, id: Id) -> Result<Reply> {
        let mut manager = self.joshua.lock().await;
        if manager.check_instance(id)?.is_some() {
            return Err(crate::joshua::JoshuaError::AlreadyRunning.into());
        }
        let mut store = self.lock()?;
        let Some(pos) = store
            .state
            .joshua_instances
            .iter()
            .position(|i| i.config.id == id)
        else {
            return Err(crate::joshua::JoshuaError::NotFound.into());
        };
        if store.state.joshua_instances[pos]
            .run_state
            .is_managed_running()
            || matches!(
                store.state.joshua_instances[pos].run_state,
                JoshuaRunState::Starting
            )
        {
            return Err(crate::joshua::JoshuaError::AlreadyRunning.into());
        }
        let provider_id = store.state.joshua_instances[pos].provider_id;
        store.state.joshua_instances.remove(pos);
        if let Some(provider) = provider_id {
            store.state.clear_managed_joshua_provider(provider);
        }
        store.persist(Some(EventKind::JoshuaRemoved { id }))?;
        Ok(Reply::Ok)
    }

    async fn abort_failed_joshua_start(
        &self,
        id: Id,
        generation: u64,
        auto_register_provider: bool,
        err: &crate::joshua::JoshuaError,
    ) -> Result<()> {
        let superseded = {
            let mut manager = self.joshua.lock().await;
            let current = manager.current_generation(id);
            if current.is_some_and(|gen_id| gen_id != generation) {
                true
            } else {
                if let Err(stop_err) = manager.stop_instance_if_generation(id, generation).await {
                    crate::error::handle("stop_failed_joshua_start", &stop_err);
                }
                false
            }
        };
        if superseded {
            return Ok(());
        }
        if !auto_register_provider {
            self.clear_joshua_instance_provider(id)?;
        }
        let mut store = self.lock()?;
        if let Some(instance) = store
            .state
            .joshua_instances
            .iter_mut()
            .find(|i| i.config.id == id)
        {
            instance.run_state = JoshuaRunState::Error {
                message: err.to_string(),
            };
            store.persist(Some(EventKind::JoshuaChanged { id }))?;
        }
        Ok(())
    }

    /// The lifecycle lock of instance `id`.
    fn joshua_lifecycle(&self, id: Id) -> Result<Arc<tokio::sync::Mutex<()>>> {
        let mut locks = self
            .joshua_lifecycle
            .lock()
            .map_err(poisoned("joshua_lifecycle"))?;
        Ok(locks.entry(id).or_default().clone())
    }

    async fn start_joshua_instance(&self, id: Id) -> Result<Reply> {
        let lifecycle = self.joshua_lifecycle(id)?;
        let _held = lifecycle.lock().await;
        self.start_joshua_locked(id).await
    }

    /// Start every configured embedded Joshua instance so its lifecycle follows
    /// the gateway's (called once during gateway daemon startup). Failures on
    /// one instance are recorded on that instance and logged without preventing
    /// the gateway from serving.
    #[cfg(unix)]
    pub(crate) async fn start_embedded_joshua(&self) {
        let ids: Vec<Id> = match self.lock() {
            Ok(store) => store
                .state
                .joshua_instances
                .iter()
                .filter(|i| i.config.embedded)
                .map(|i| i.config.id)
                .collect(),
            Err(err) => {
                crate::error::handle("start_embedded_joshua", &err);
                return;
            }
        };
        for id in ids {
            if let Err(err) = self.start_joshua_instance(id).await {
                crate::error::handle("start_embedded_joshua", &err);
                if let Ok(mut store) = self.lock()
                    && let Some(instance) = store
                        .state
                        .joshua_instances
                        .iter_mut()
                        .find(|i| i.config.id == id && !i.run_state.is_running())
                {
                    instance.run_state = JoshuaRunState::Error {
                        message: err.to_string(),
                    };
                    if let Err(persist_err) = store.persist(Some(EventKind::JoshuaChanged { id })) {
                        crate::error::handle("start_embedded_joshua_persist", &persist_err);
                    }
                }
            }
        }
    }

    /// Stop all gateway-owned Joshua instances (including embedded engines) on
    /// daemon teardown, covering shutdown paths that bypass `Command::Shutdown`.
    #[cfg(unix)]
    pub(crate) async fn stop_joshua_on_shutdown(&self) {
        self.joshua.lock().await.stop_all().await;
        if let Ok(mut store) = self.lock() {
            store.state.reset_runtime_joshua();
            if let Err(err) = store.persist(Some(EventKind::SettingsChanged)) {
                crate::error::handle("stop_joshua_on_shutdown", &err);
            }
        }
    }

    async fn stop_joshua_instance(&self, id: Id) -> Result<Reply> {
        let lifecycle = self.joshua_lifecycle(id)?;
        let _held = lifecycle.lock().await;
        self.stop_joshua_locked(id).await
    }

    async fn restart_joshua_instance(&self, id: Id) -> Result<Reply> {
        let lifecycle = self.joshua_lifecycle(id)?;
        let _held = lifecycle.lock().await;
        self.stop_joshua_locked(id).await?;
        self.start_joshua_locked(id).await
    }

    async fn start_joshua_locked(&self, id: Id) -> Result<Reply> {
        let (config, build, root) = {
            let store = self.lock()?;
            let instance = store
                .state
                .joshua_instance(id)
                .ok_or(crate::joshua::JoshuaError::NotFound)?;
            (
                instance.config.clone(),
                joshua_launch_build(instance),
                store.root.clone(),
            )
        };

        let auth = self.joshua_auth(&config)?;

        let (pid, generation, exposed) = {
            let mut manager = self.joshua.lock().await;
            let (pid, generation) = manager
                .start_instance(&config, build.as_deref(), &root)
                .await?;
            // Serving it to outside tools is part of the start: a listener
            // that cannot open stops the instance rather than leave it
            // running without what its settings ask for (INT-113).
            #[cfg(unix)]
            let exposed = {
                let check = std::sync::Arc::new(VaultKeyCheck {
                    root: root.clone(),
                    pairing: self.pairing.clone(),
                    credential: config
                        .expose
                        .as_ref()
                        .map(|expose| expose.credential.trim().to_owned())
                        .unwrap_or_default(),
                    destination: config
                        .expose
                        .as_ref()
                        .and_then(|expose| expose.origin().ok())
                        .unwrap_or_default(),
                });
                match manager.expose_instance(&config, &root, check).await {
                    Ok(exposed) => exposed,
                    Err(err) => {
                        if let Err(stop) = manager.stop_instance(id).await {
                            crate::error::handle("stop_joshua_after_exposure", &stop);
                        }
                        return Err(err.into());
                    }
                }
            };
            #[cfg(not(unix))]
            let exposed = None;
            (pid, generation, exposed)
        };

        // Mark Starting immediately so the process stays controllable even if interrupted.
        {
            let mut store = self.lock()?;
            if let Some(instance) = store
                .state
                .joshua_instances
                .iter_mut()
                .find(|i| i.config.id == id)
            {
                instance.run_state = JoshuaRunState::Starting;
                store.persist(Some(EventKind::JoshuaChanged { id }))?;
            }
        }

        // Wait for Joshua's API (`/v1/models`) to answer, checking process liveness.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut probe_err = None;
        loop {
            let (alive, embedded) = {
                let mut manager = self.joshua.lock().await;
                let alive = manager.check_instance_generation(id, generation)?;
                let embedded = manager.embedded_handle(id);
                (alive, embedded)
            };
            if alive.is_none() {
                break;
            }
            match crate::joshua::probe_instance(&config, Some(pid), auth.clone(), embedded).await {
                Ok((run_state, _)) if run_state.is_running() => break,
                Ok(_) => {}
                Err(err) => {
                    probe_err = Some(err);
                    break;
                }
            }
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }

        if let Some(err) = probe_err {
            self.abort_failed_joshua_start(id, generation, config.auto_register_provider, &err)
                .await?;
            return Err(err.into());
        }

        let (managed_pid, superseded, embedded) = {
            let mut manager = self.joshua.lock().await;
            let current = manager.current_generation(id);
            let superseded = current.is_some_and(|gen_id| gen_id != generation);
            let (managed, embedded) = if superseded {
                (None, None)
            } else {
                (
                    manager.check_instance_generation(id, generation)?,
                    manager.embedded_handle(id),
                )
            };
            (managed, superseded, embedded)
        };
        if superseded {
            return Err(crate::joshua::JoshuaError::AlreadyRunning.into());
        }
        let (run_state, models) =
            match crate::joshua::probe_instance(&config, managed_pid, auth.clone(), embedded).await
            {
                Ok(probed) => probed,
                Err(err) => {
                    self.abort_failed_joshua_start(
                        id,
                        generation,
                        config.auto_register_provider,
                        &err,
                    )
                    .await?;
                    return Err(err.into());
                }
            };
        // An embedded instance runs the joshua crate already in this build:
        // there is no executable on a host to detect.
        let detection = if config.embedded {
            crate::joshua::BinaryDetection::default()
        } else {
            crate::joshua::detect_binary(&config.host, build.as_deref())
                .await
                .unwrap_or_default()
        };

        // Distinguish exited process vs. readiness timeout vs. genuinely ready.
        if !run_state.is_running() {
            if !config.auto_register_provider {
                self.clear_joshua_instance_provider(id)?;
            }
            let failure_state = if managed_pid.is_none() {
                let detail = Self::read_log_tail(&root.join(format!("joshua-{}.log", id.simple())))
                    .unwrap_or_else(|| "process exited without log output".to_owned());
                JoshuaRunState::Error {
                    message: detail.clone(),
                }
            } else {
                JoshuaRunState::Starting
            };
            {
                let mut store = self.lock()?;
                if let Some(instance) = store
                    .state
                    .joshua_instances
                    .iter_mut()
                    .find(|i| i.config.id == id)
                {
                    instance.run_state = failure_state.clone();
                    instance.models = models;
                    if detection.installed_version.is_some() {
                        instance.installed_version = detection.installed_version;
                    }
                    if detection.binary_path.is_some() {
                        instance.binary_path = detection.binary_path;
                    }
                    store.persist(Some(EventKind::JoshuaChanged { id }))?;
                }
            }
            return match failure_state {
                JoshuaRunState::Error { message } => {
                    Err(crate::joshua::JoshuaError::StartupExited { detail: message }.into())
                }
                _ => Err(crate::joshua::JoshuaError::StartupTimeout.into()),
            };
        }

        let provider_id = self.ensure_joshua_provider(id)?;

        let updated = {
            let mut store = self.lock()?;
            let instance = store
                .state
                .joshua_instances
                .iter_mut()
                .find(|i| i.config.id == id)
                .ok_or(crate::joshua::JoshuaError::NotFound)?;
            instance.run_state = run_state;
            instance.exposed = exposed;
            instance.models = models;
            if detection.installed_version.is_some() {
                instance.installed_version = detection.installed_version;
            }
            if detection.binary_path.is_some() {
                instance.binary_path = detection.binary_path;
            }
            let copy = instance.clone();
            store.persist(Some(EventKind::JoshuaChanged { id }))?;
            copy
        };

        if let Some(provider) = provider_id {
            self.refresh_provider_catalog_best_effort(provider).await;
        }

        Ok(Reply::JoshuaInstance(Box::new(updated)))
    }

    async fn stop_joshua_locked(&self, id: Id) -> Result<Reply> {
        let config = {
            let store = self.lock()?;
            let instance = store
                .state
                .joshua_instance(id)
                .ok_or(crate::joshua::JoshuaError::NotFound)?;
            if instance.run_state.is_external() {
                return Err(crate::joshua::JoshuaError::ExternalProcess.into());
            }
            instance.config.clone()
        };

        let stopped = {
            let mut manager = self.joshua.lock().await;
            manager.stop_instance(id).await?
        };
        let auth = self.joshua_auth(&config)?;
        if !stopped {
            let (probe_state, _) =
                crate::joshua::probe_instance(&config, None, auth.clone(), None).await?;
            if probe_state.is_external() {
                return Err(crate::joshua::JoshuaError::ExternalProcess.into());
            }
        }

        if config.auto_register_provider {
            let store = self.lock()?;
            if let Some(provider) = store.state.joshua_instance(id).and_then(|i| i.provider_id) {
                self.cancel_runs_for_provider(&store, provider)?;
            }
        } else {
            self.clear_joshua_instance_provider(id)?;
        }
        // A server this gateway just stopped is stopped, whatever a probe of
        // its closed port says (the broker reports a refused connection as
        // an error for an instance with a credential).
        // The model list is then kept as it was: the files are still there.
        let (run_state, models) =
            match crate::joshua::probe_instance(&config, None, auth, None).await {
                Ok((run_state, models)) => (run_state, Some(models)),
                Err(_) if stopped => (JoshuaRunState::Stopped, None),
                Err(err) => return Err(err.into()),
            };
        let updated = {
            let mut store = self.lock()?;
            let instance = store
                .state
                .joshua_instances
                .iter_mut()
                .find(|i| i.config.id == id)
                .ok_or(crate::joshua::JoshuaError::NotFound)?;
            instance.run_state = run_state;
            instance.exposed = None;
            if let Some(models) = models {
                instance.models = models;
            }
            let copy = instance.clone();
            store.persist(Some(EventKind::JoshuaChanged { id }))?;
            copy
        };
        Ok(Reply::JoshuaInstance(Box::new(updated)))
    }

    async fn refresh_joshua_instance(&self, id: Id) -> Result<Reply> {
        let (config, build) = {
            let store = self.lock()?;
            let instance = store
                .state
                .joshua_instance(id)
                .ok_or(crate::joshua::JoshuaError::NotFound)?;
            (instance.config.clone(), joshua_launch_build(instance))
        };
        let (managed_pid, embedded) = {
            let mut manager = self.joshua.lock().await;
            (manager.check_instance(id)?, manager.embedded_handle(id))
        };
        let auth = self.joshua_auth(&config)?;
        let (run_state, models) =
            crate::joshua::probe_instance(&config, managed_pid, auth, embedded).await?;
        // An embedded instance runs the joshua crate already in this build:
        // there is no executable, installation or host build to detect.
        let detection = if config.embedded {
            crate::joshua::BinaryDetection::default()
        } else {
            crate::joshua::detect_binary(&config.host, build.as_deref())
                .await
                .unwrap_or_default()
        };
        let installed_commit = match detection.binary_path.as_deref() {
            Some(path) => crate::joshua::detect_installed_commit(&config.host, path).await,
            None => None,
        };
        let latest_commit = if config.embedded {
            None
        } else {
            crate::joshua::latest_commit().await
        };
        // Shown as a recommendation only; a failed probe leaves the last one.
        let host_backends = if config.embedded {
            None
        } else {
            match crate::joshua::detect_backends(&config.host).await {
                Ok(found) => Some(found),
                Err(err) => {
                    crate::error::handle("detect_joshua_backends", &err);
                    None
                }
            }
        };

        let provider_id = if run_state.is_running() {
            self.ensure_joshua_provider(id)?
        } else {
            if !config.auto_register_provider {
                self.clear_joshua_instance_provider(id)?;
            }
            None
        };

        let updated = {
            let mut store = self.lock()?;
            let instance = store
                .state
                .joshua_instances
                .iter_mut()
                .find(|i| i.config.id == id)
                .ok_or(crate::joshua::JoshuaError::NotFound)?;
            instance.run_state = run_state;
            instance.models = models;
            instance.installed_version = detection.installed_version;
            instance.binary_path = detection.binary_path;
            instance.installed_commit = installed_commit;
            if latest_commit.is_some() {
                instance.latest_commit = latest_commit;
            }
            if host_backends.is_some() {
                instance.host_backends = host_backends;
            }
            let copy = instance.clone();
            store.persist(Some(EventKind::JoshuaChanged { id }))?;
            copy
        };

        if let Some(provider) = provider_id {
            self.refresh_provider_catalog_best_effort(provider).await;
        }
        Ok(Reply::JoshuaInstance(Box::new(updated)))
    }

    async fn install_joshua(&self, id: Id, update: bool) -> Result<Reply> {
        let config = {
            let store = self.lock()?;
            let instance = store
                .state
                .joshua_instance(id)
                .ok_or(crate::joshua::JoshuaError::NotFound)?;
            if instance.deploy_running {
                return Err(crate::joshua::JoshuaError::AlreadyRunning.into());
            }
            instance.config.clone()
        };
        // An embedded engine is compiled into Agent 206: updating it means
        // updating Agent 206, never installing a `joshua` binary on a host.
        if config.embedded {
            return Err(crate::joshua::JoshuaError::EmbeddedInstall.into());
        }

        // Probe the configured endpoint first, so the instance's state is
        // current. An install is offered even beside an externally started
        // server: each build goes into its own root under
        // `.cargo/joshua-builds`, never over `~/.cargo/bin/joshua`, and
        // Cargo replaces a file by rename, so a running server keeps its
        // executable until it is restarted.
        let managed_pid = {
            let mut manager = self.joshua.lock().await;
            manager.check_instance(id)?
        };
        // A probe that fails (an API key the server rejects, say) keeps the
        // last known state: the install itself does not talk to the server.
        let probed: Result<_> = match self.joshua_auth(&config) {
            Ok(auth) => crate::joshua::probe_instance(&config, managed_pid, auth, None)
                .await
                .map_err(GatewayError::from),
            Err(err) => Err(err),
        };
        let probed = probed
            .inspect_err(|err| {
                tracing::warn!(
                    error = err as &dyn std::error::Error,
                    "joshua probe before install failed; installing anyway"
                );
            })
            .ok();
        // An instance that chose no backends builds what this host supports
        // now; the probe runs before the deploy is marked running.
        let host_backends = match &config.build_backends {
            Some(_) => None,
            None => Some(crate::joshua::detect_backends(&config.host).await?),
        };
        let backends = config.build_backends.clone().unwrap_or_else(|| {
            host_backends
                .as_ref()
                .map(a206_core::JoshuaHostBackends::recommended)
                .unwrap_or_default()
        });

        let host = {
            let mut store = self.lock()?;
            let instance = store
                .state
                .joshua_instances
                .iter_mut()
                .find(|i| i.config.id == id)
                .ok_or(crate::joshua::JoshuaError::NotFound)?;
            if instance.deploy_running {
                return Err(crate::joshua::JoshuaError::AlreadyRunning.into());
            }
            if let Some((probed_state, probed_models)) = probed {
                instance.run_state = probed_state;
                instance.models = probed_models;
            }
            instance.deploy_running = true;
            instance.deploy_log.clear();
            if host_backends.is_some() {
                instance.host_backends = host_backends;
            }
            instance.push_deploy_line(if update {
                "Starting joshua update…".to_owned()
            } else {
                "Starting joshua install…".to_owned()
            });
            instance.push_deploy_line(if backends.is_empty() {
                "Building for CPU only.".to_owned()
            } else {
                let names: Vec<&str> = backends.iter().map(|b| b.label()).collect();
                format!("Building with GPU backends: {}.", names.join(", "))
            });
            let host = instance.config.host.clone();
            store.persist(Some(EventKind::JoshuaChanged { id }))?;
            host
        };

        // Detached background install/update job; streams output lines into `deploy_log`
        // and updates `deploy_running` + `installed_version` on completion.
        let gateway = self.clone();
        let installed = backends.clone();
        tokio::spawn(async move {
            let gw_line = gateway.clone();
            let result = crate::joshua::install_or_update(&host, update, &backends, move |line| {
                if let Ok(mut store) = gw_line.lock()
                    && let Some(inst) = store
                        .state
                        .joshua_instances
                        .iter_mut()
                        .find(|i| i.config.id == id)
                {
                    inst.push_deploy_line(line);
                    if let Err(err) = store.persist(Some(EventKind::JoshuaChanged { id })) {
                        crate::error::handle("persist_joshua_deploy_line", &err);
                    }
                }
            })
            .await;
            // What was just built, read before the store is locked.
            let built_commit = match &result {
                Ok(detection) => match detection.binary_path.as_deref() {
                    Some(path) => crate::joshua::detect_installed_commit(&host, path).await,
                    None => None,
                },
                Err(_) => None,
            };
            // Any successful install restarts a server Agent 206 started, so
            // it runs the build just verified, whatever it was launched from;
            // one started elsewhere can only be restarted by whoever started it.
            let managed = match gateway.joshua.lock().await.check_instance(id) {
                Ok(pid) => pid.is_some(),
                Err(err) => {
                    crate::error::handle("check_joshua_after_install", &err);
                    false
                }
            };

            let mut restart = false;
            if let Ok(mut store) = gateway.lock()
                && let Some(inst) = store
                    .state
                    .joshua_instances
                    .iter_mut()
                    .find(|i| i.config.id == id)
            {
                // An install for an account the instance has since left
                // says nothing about where it runs now.
                let moved = !crate::joshua::same_account(&inst.config.host, &host);
                let installed_ok = result.is_ok() && !moved;
                match result {
                    Ok(_) if moved => {
                        inst.push_deploy_line(
                            "Install finished for the instance's previous host; install again for the new one."
                                .to_owned(),
                        );
                    }
                    Ok(detection) => {
                        inst.installed_version = detection.installed_version;
                        inst.binary_path = detection.binary_path;
                        inst.installed_backends = Some(installed);
                        // A fresh install is the newest commit at the time;
                        // the shared lookup learns it too, so the next
                        // refresh does not bring back an older cached answer.
                        if let Some(commit) = &built_commit {
                            crate::joshua::note_latest_commit(commit);
                            inst.latest_commit = Some(commit.clone());
                        }
                        inst.installed_commit = built_commit;
                        inst.push_deploy_line("Install complete.".to_owned());
                    }
                    Err(err) => {
                        inst.push_deploy_line(format!("Install failed: {err}"));
                    }
                }
                if installed_ok && managed {
                    restart = true;
                    inst.push_deploy_line("Restarting joshua on the new build…".to_owned());
                } else if installed_ok && inst.run_state.is_external() {
                    inst.push_deploy_line(
                        "This server was started outside Agent 206; restart it to use the new build."
                            .to_owned(),
                    );
                }
                // The deploy stays running through the restart, so a second
                // install cannot start under it.
                inst.deploy_running = restart;
                if let Err(err) = store.persist(Some(EventKind::JoshuaChanged { id })) {
                    crate::error::handle("persist_joshua_deploy", &err);
                }
            }
            if !restart {
                return;
            }

            let line = match gateway.restart_joshua_instance(id).await {
                Ok(_) => "Joshua restarted on the new build.".to_owned(),
                Err(err) => {
                    crate::error::handle("restart_joshua_after_install", &err);
                    format!("Restart failed: {err}")
                }
            };
            if let Ok(mut store) = gateway.lock()
                && let Some(inst) = store
                    .state
                    .joshua_instances
                    .iter_mut()
                    .find(|i| i.config.id == id)
            {
                inst.deploy_running = false;
                inst.push_deploy_line(line);
                if let Err(err) = store.persist(Some(EventKind::JoshuaChanged { id })) {
                    crate::error::handle("persist_joshua_deploy", &err);
                }
            }
        });

        let snapshot = self
            .lock()?
            .state
            .joshua_instance(id)
            .cloned()
            .ok_or(crate::joshua::JoshuaError::NotFound)?;
        Ok(Reply::JoshuaInstance(Box::new(snapshot)))
    }

    async fn load_joshua_model(
        &self,
        instance_id: Id,
        model: String,
        n_ctx: Option<u32>,
    ) -> Result<Reply> {
        let config = {
            let store = self.lock()?;
            store
                .state
                .joshua_instance(instance_id)
                .ok_or(crate::joshua::JoshuaError::NotFound)?
                .config
                .clone()
        };
        let client = self.joshua_client(&config).await?;
        client
            .load_model(&model, n_ctx)
            .await
            .map_err(crate::joshua::JoshuaError::Api)?;
        self.refresh_joshua_instance(instance_id).await
    }

    async fn unload_joshua_model(&self, instance_id: Id, model_id: String) -> Result<Reply> {
        let config = {
            let store = self.lock()?;
            store
                .state
                .joshua_instance(instance_id)
                .ok_or(crate::joshua::JoshuaError::NotFound)?
                .config
                .clone()
        };
        let client = self.joshua_client(&config).await?;
        client
            .unload_model(&model_id)
            .await
            .map_err(crate::joshua::JoshuaError::Api)?;
        self.refresh_joshua_instance(instance_id).await
    }

    async fn delete_joshua_model(&self, instance_id: Id, path: String) -> Result<Reply> {
        let (config, was_live) = {
            let store = self.lock()?;
            let inst = store
                .state
                .joshua_instance(instance_id)
                .ok_or(crate::joshua::JoshuaError::NotFound)?;
            let live =
                inst.run_state.is_running() || matches!(inst.run_state, JoshuaRunState::Starting);
            (inst.config.clone(), live)
        };
        let owned_alive = {
            let mut manager = self.joshua.lock().await;
            manager.check_instance(instance_id)?.is_some()
        };
        // Query authoritative live load state so a model auto-loaded by a recent chat
        // cannot be deleted out from under Joshua. Refuse if a live engine's status
        // cannot be determined.
        let status_result = match self.joshua_client(&config).await {
            Ok(client) => client.status().await,
            Err(_) if config.embedded && !was_live && !owned_alive => {
                // Stopped embedded engine has no live models loaded.
                Ok(crate::joshua::client::ServerStatus {
                    version: None,
                    models: vec![],
                })
            }
            Err(err) => return Err(err),
        };
        match status_result {
            Ok(status) => {
                let stem = std::path::Path::new(&path)
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned());
                let is_loaded = status
                    .models
                    .iter()
                    .any(|m| m.id == path || stem.as_deref() == Some(m.id.as_str()));
                if is_loaded {
                    return Err(crate::joshua::JoshuaError::ModelLoaded.into());
                }
            }
            Err(err) if was_live || owned_alive || crate::joshua::is_auth_or_broker_error(&err) => {
                return Err(crate::joshua::JoshuaError::Api(err).into());
            }
            Err(_) => {}
        }
        crate::joshua::delete_model_file(&config.host, &config.models_dir, &path).await?;
        self.refresh_joshua_instance(instance_id).await
    }

    async fn download_hub_model(
        &self,
        instance_id: Id,
        repo_id: String,
        file_path: String,
    ) -> Result<Reply> {
        self.download_model_files(
            instance_id,
            ModelSource::HuggingFace,
            repo_id,
            vec![file_path],
            None,
            None,
        )
        .await
    }
    pub async fn request(&self, request: Request<Command>) -> Response<Reply> {
        self.request_with_effect(request).await.0
    }
    /// The stop effect belongs only to fresh execution, never a durable replay.
    async fn request_with_effect(&self, request: Request<Command>) -> (Response<Reply>, bool) {
        self.dispatch(request, false).await
    }
    /// Run a command on behalf of background work (a scheduled job or messenger
    /// turn) that was already admitted before graceful draining began.
    pub(super) async fn request_admitted(
        &self,
        request: Request<Command>,
        _work: &BackgroundWork,
    ) -> Response<Reply> {
        self.dispatch(request, true).await.0
    }
    async fn dispatch(
        &self,
        request: Request<Command>,
        already_admitted: bool,
    ) -> (Response<Reply>, bool) {
        let id = request.id;
        let operation = request.body.name();
        let span = tracing::info_span!("request", %id, operation);
        let (body, stop) =
            tracing::Instrument::instrument(self.execute(request, already_admitted), span).await;
        let body = match body {
            Ok(reply) => reply,
            Err(error) => Reply::Error(crate::error::correlated(operation, id, &error)),
        };
        (Response { id, body }, stop)
    }
    async fn execute(
        &self,
        request: Request<Command>,
        already_admitted: bool,
    ) -> (Result<Reply>, bool) {
        let id = request.id;
        let operation = request.body.name();
        if self.sealed
            && let Some(feature) = unsealed_writes(&request.body)
        {
            return (Err(GatewayError::Sealed(feature)), false);
        }
        if self.locked.load(std::sync::atomic::Ordering::SeqCst)
            && !matches!(request.body, Command::Shutdown)
        {
            return (Err(GatewayError::EnvironmentLocked), false);
        }
        let is_shutdown = matches!(request.body, Command::Shutdown);
        let _active = if !matches!(
            request.body,
            Command::Snapshot
                | Command::GatewayStatus
                | Command::Shutdown
                | Command::Drain
                | Command::CancelDrain
                | Command::Events { .. }
                | Command::Subscribe { .. }
                | Command::Unsubscribe { .. }
                | Command::PairBroker { .. }
        ) {
            let Ok(mut admission) = self.admission.lock() else {
                return (
                    Err(GatewayError::Poisoned {
                        lock: "gateway admission",
                    }),
                    false,
                );
            };
            // In-flight runs and downloads can still be approved, answered,
            // steered, paused, resumed or cancelled while gracefully draining
            // so they can finish cleanly instead of deadlocking. Background
            // work already admitted before drain can also complete its Send.
            let in_flight_control = already_admitted
                || matches!(
                    request.body,
                    Command::ResolveApproval { .. }
                        | Command::AnswerPrompt { .. }
                        | Command::AnswerFolderRequest { .. }
                        | Command::CancelRun { .. }
                        | Command::CancelRunOf { .. }
                        | Command::Steer { .. }
                        | Command::PauseRun { .. }
                        | Command::ResumeRun { .. }
                        | Command::CancelDownload { .. }
                        | Command::PauseDownload { .. }
                        | Command::PauseDownloadGroup { .. }
                        | Command::CancelDownloadGroup { .. }
                        | Command::BackendLoginStatus { .. }
                        | Command::SendBackendLoginInput { .. }
                        | Command::CancelBackendLogin { .. }
                );
            if admission.shutting_down || (admission.draining && !in_flight_control) {
                return (Err(GatewayError::Draining), false);
            }
            admission.active += 1;
            Some(ActiveRequest(self.admission.clone()))
        } else {
            None
        };
        let mutation = !matches!(
            request.body,
            Command::Snapshot
                | Command::GatewayStatus
                | Command::Drain
                | Command::CancelDrain
                | Command::JoshuaStatus
                | Command::JoshuaOptions
                | Command::DetectCodingAgent { .. }
                // Sign-in sessions are ephemeral in-memory PTY sessions and
                // SendBackendLoginInput may carry sensitive vendor replies, so
                // none of them may enter the persistent request journal.
                | Command::StartBackendLogin { .. }
                | Command::BackendLoginStatus { .. }
                | Command::SendBackendLoginInput { .. }
                | Command::CancelBackendLogin { .. }
                | Command::SearchModelHub { .. }
                | Command::ListHubModelFiles { .. }
                | Command::ListOpenFaceMirrors
                | Command::SearchModelSource { .. }
                | Command::ListModelSourceFiles { .. }
                | Command::Events { .. }
                | Command::Subscribe { .. }
                | Command::Unsubscribe { .. }
                | Command::ListThreads { .. }
                | Command::GitStatus { .. }
                | Command::ListFolders { .. }
                | Command::ReadDocument { .. }
                | Command::ListFiles { .. }
                | Command::GitDiff { .. }
                | Command::ReadImage { .. }
                // Storing the same bytes again is harmless, and a receipt
                // could outlive the image it describes: images never sent
                // are removed.
                | Command::StageImage { .. }
                // Reading attached paths changes nothing until they are
                // sent, and their contents must not enter the journal.
                | Command::AttachPaths { .. }
                | Command::SuggestPaths { .. }
                // Extension output can carry workspace content, so it is
                // never persisted in the request journal.
                | Command::OpenPanel { .. }
                | Command::CallTool { .. }
                | Command::Skills
                | Command::AgentProfiles
                | Command::AgentTeams
                | Command::Agents
                | Command::Agent { .. }
                | Command::PersonalityProposal { .. }
                | Command::MigrationPlan
                | Command::PreviewImport { .. }
                | Command::PreviewSourceImport { .. }
                | Command::ReadSkill { .. }
                | Command::ProjectSkills { .. }
                | Command::ReadProjectSkill { .. }
                | Command::ListTools { .. }
                // Read-only; its reply copies message text.
                | Command::SearchMessages { .. }
                | Command::Activity { .. }
                | Command::JobRuns { .. }
                | Command::Tickets { .. }
                | Command::Ticket { .. }
                | Command::TicketHistory { .. }
                | Command::TicketTrail { .. }
                | Command::AgentQueue { .. }
                | Command::Peers
                // Never journal a pairing: request bodies are persisted.
                | Command::PairBroker { .. }
        );
        let begin = if mutation {
            self.lock()
                .and_then(|mut store| Ok(store.begin(id, &journal_form(&request.body))?))
        } else {
            Ok(None)
        };
        match begin {
            Ok(Some(reply)) => (Ok(reply), false),
            Err(error) => (Err(error), false),
            Ok(None) => {
                // A failed command is a reply: persist its report as the receipt.
                let reply = match self.handle(request.body).await {
                    Ok(reply) => reply,
                    Err(error) => Reply::Error(crate::error::correlated(operation, id, &error)),
                };
                if mutation {
                    // In-flight MCP calls re-check their authorization.
                    self.mcp.state_changed();
                }
                let stop = is_shutdown && matches!(reply, Reply::Ok);
                if mutation
                    && let Err(error) = self
                        .lock()
                        .and_then(|s| s.finish(id, &reply).map_err(GatewayError::Receipt))
                {
                    return (Err(error), stop);
                }
                (Ok(reply), stop)
            }
        }
    }
    /// Put a thread on `backend` (and ACP agent `agent`) with these grants.
    fn set_backend(
        &self,
        id: Id,
        backend: CodingBackend,
        agent: Option<String>,
        mut capabilities: BTreeSet<Capability>,
    ) -> Result<Reply> {
        Capability::implied(&mut capabilities);
        let mut store = self.lock()?;
        let thread = store.thread(id)?;
        staffing::check_not_staffed(thread)?;
        check(
            !thread.state.is_active(),
            GatewayError::Conflict("stop the run before changing backend permissions"),
        )?;
        check(
            thread.parent.is_none(),
            GatewayError::Denied("delegated threads cannot change backend grants"),
        )?;
        if backend == CodingBackend::Acp && thread.chat.is_some() {
            return Err(crate::backends::BackendError::SharedSignIn.into());
        }
        check(
            capabilities.iter().all(|c| backend.grantable().contains(c))
                && capabilities.is_subset(&thread.mode.ceiling()),
            GatewayError::Denied("backend capability is unavailable in this mode"),
        )?;
        check(
            !capabilities.contains(&Capability::WriteWorkspace)
                || capabilities.contains(&Capability::ReadWorkspace),
            GatewayError::Invalid("write access also requires read access"),
        )?;
        check(
            !capabilities.contains(&Capability::GitWrite)
                || capabilities.contains(&Capability::GitRead),
            GatewayError::Invalid("staging and committing in git also require reading it"),
        )?;
        // Only the network and the web reach beyond the project.
        check(
            capabilities
                .iter()
                .all(|c| matches!(c, Capability::Network | Capability::Web))
                || thread.project.is_some(),
            GatewayError::Invalid("associate a project before granting workspace tools"),
        )?;
        if backend != CodingBackend::Native {
            check(
                store
                    .state
                    .settings
                    .backends
                    .iter()
                    .any(|b| b.serves(backend, agent.as_deref())),
                GatewayError::Invalid("configure the coding backend in Connections first"),
            )?;
        }
        let thread = store.thread_mut(id)?;
        let preserved: BTreeSet<Capability> = if thread.backend == backend {
            thread
                .grant
                .capabilities
                .iter()
                .copied()
                .filter(|c| !backend.grantable().contains(c) && thread.mode.ceiling().contains(c))
                .collect()
        } else {
            BTreeSet::new()
        };
        thread.backend = backend;
        thread.acp_agent = agent;
        thread.backend_activity = None;
        thread.grant.capabilities = capabilities.union(&preserved).copied().collect();
        store.persist(Some(EventKind::ThreadChanged { id }))?;
        drop(store);
        self.policy_changed();
        self.grants_changed()?;
        Ok(Reply::Ok)
    }
    fn save_settings(&self, settings: Box<Settings>) -> Result<Reply> {
        self.save_settings_with(settings, |_| Ok(|_: &mut Store| Vec::new()))
    }
    /// [`Gateway::save_settings`], also checking `also` under the same lock
    /// after every other check and before anything is written: its refusal
    /// leaves everything as it was. The change it returns runs once the
    /// settings are written, and its events are persisted in the settings'
    /// own transaction.
    fn save_settings_with<M: FnOnce(&mut Store) -> Vec<EventKind>>(
        &self,
        mut settings: Box<Settings>,
        also: impl FnOnce(&Store) -> Result<M>,
    ) -> Result<Reply> {
        provider::validate_presets(&settings.provider_presets)?;
        // The main profile's providers come from the main broker, never
        // from a settings edit (ENV-017): kept as they are below, and their
        // ids stay theirs whatever the edit marks.
        let (shared_ids, previous_backends, state_root): (
            BTreeSet<Id>,
            Vec<BackendConfig>,
            PathBuf,
        ) = {
            let store = self.lock()?;
            let shared_ids = store
                .state
                .settings
                .providers
                .iter()
                .filter(|p| p.shared)
                .map(|p| p.id)
                .collect();
            (
                shared_ids,
                store.state.settings.backends.clone(),
                store.root.clone(),
            )
        };
        settings
            .providers
            .retain(|p| !p.shared && !shared_ids.contains(&p.id));
        messengers::validate(&settings.messengers)?;
        // A messenger chat starts a plain conversation (INT-070 binds it to
        // an agent later), which never runs in an agent-only mode.
        for messenger in &settings.messengers {
            not_agent_only(messenger.mode)?;
        }
        pushes::validate(&mut settings.git_credentials)?;
        a206_core::web_search::validate(&settings.search_services)?;
        let mut backend_kinds = BTreeSet::new();
        for backend in &settings.backends {
            crate::backends::validate_config(backend)?;
            let unchanged = previous_backends.iter().any(|prev| {
                prev.kind == backend.kind
                    && prev.agent.as_ref().map(|a| a.id.as_str())
                        == backend.agent.as_ref().map(|a| a.id.as_str())
                    && prev.executable == backend.executable
                    && prev.runtime_root == backend.runtime_root
                    && prev.adapter_script == backend.adapter_script
            });
            if !unchanged {
                crate::backends::validate_installed_paths(backend, &state_root)?;
            }
            check(
                backend_kinds.insert((
                    backend.kind.label(),
                    backend.agent.as_ref().map(|agent| agent.id.as_str()),
                )),
                GatewayError::Invalid("duplicate coding backend configuration"),
            )?;
        }
        let mut ids = BTreeSet::new();
        for config in &settings.providers {
            check(
                ids.insert(config.id),
                GatewayError::Invalid("duplicate provider id"),
            )?;
            provider::endpoint(config, "models")?;
            check(
                !config.label.trim().is_empty(),
                GatewayError::Invalid("provider label is required"),
            )?;
        }
        for mode in Mode::ALL {
            check(
                settings.prompts.iter().filter(|p| p.mode == mode).count() == 1,
                GatewayError::Invalid("each mode needs exactly one prompt"),
            )?;
        }
        // Operate and Manage may have one; without it they take their default.
        for mode in [Mode::Operate, Mode::Manage] {
            check(
                settings.prompts.iter().filter(|p| p.mode == mode).count() <= 1,
                GatewayError::Invalid("each mode has at most one prompt"),
            )?;
        }
        for prompt in &mut settings.prompts {
            if let Some(custom) = &mut prompt.default_capabilities {
                Capability::implied(custom);
                let ceiling = prompt.mode.ceiling();
                custom.retain(|c| ceiling.contains(c));
                check(
                    !custom.contains(&Capability::WriteWorkspace)
                        || custom.contains(&Capability::ReadWorkspace),
                    GatewayError::Invalid("write access also requires read access"),
                )?;
                check(
                    !custom.contains(&Capability::GitWrite)
                        || custom.contains(&Capability::GitRead),
                    GatewayError::Invalid("staging and committing in git also require reading it"),
                )?;
            }
        }
        check(
            settings.default_tool_budget.starts_conversations(),
            GatewayError::Invalid(
                "default tool budget rounds and tool calls must be 1..=256 and tokens nonzero",
            ),
        )?;
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let mut store = self.lock()?;
        settings.providers.extend(
            (store.state.settings.providers.iter())
                .filter(|p| p.shared && !ids.contains(&p.id))
                .cloned(),
        );
        // A default whose provider is gone is cleared, unless it was already
        // gone before this edit and the edit kept it: a shared provider the
        // environment cannot list for now comes back with its default.
        if let Some(ref model) = settings.default_model
            && !settings.providers.iter().any(|p| p.id == model.provider)
            && (store.state.settings.default_model.as_ref() != Some(model)
                || store
                    .state
                    .settings
                    .providers
                    .iter()
                    .any(|p| p.id == model.provider))
        {
            settings.default_model = None;
        }
        let mut hidden = a206_sandbox::hidden_home_paths();
        hidden.push(store.root.clone());
        settings.program_directories = crate::exec_tool::programs::validate(
            &settings.program_directories,
            &store.state.settings.program_directories,
            &hidden,
            home.as_deref(),
            &store.root,
        )?;
        check(
            settings.revision == store.state.settings.revision,
            GatewayError::Conflict(
                "settings changed in another operation; refresh and retry your change",
            ),
        )?;
        // Skill approval is its own user operation, never a settings edit.
        settings.enabled_skills = store.state.settings.enabled_skills.clone();
        settings.enabled_project_skills = store.state.settings.enabled_project_skills.clone();
        // So are folder grants (FILE-031) and workspace trust (AUTH-039, AUTH-004).
        settings.folder_grants = store.state.settings.folder_grants.clone();
        settings.trusted_workspaces = store.state.settings.trusted_workspaces.clone();
        let mcp_servers = Self::mcp_statuses(
            &store.state,
            &settings.mcp_servers,
            &settings.program_directories,
        )?;
        let mut protected_joshua_providers: Vec<Id> = store
            .state
            .joshua_instances
            .iter()
            .filter(|instance| instance.run_state.is_managed_running())
            .filter_map(|instance| instance.provider_id)
            .collect();
        if let Some(id) = store.state.managed_joshua_provider
            && !protected_joshua_providers.contains(&id)
        {
            protected_joshua_providers.push(id);
        }
        for id in protected_joshua_providers {
            let owned = store
                .state
                .settings
                .providers
                .iter()
                .find(|provider| provider.id == id)
                .ok_or(GatewayError::Conflict(
                    "managed Joshua connection is missing; stop Joshua before applying settings",
                ))?;
            check(
                settings
                    .providers
                    .iter()
                    .find(|provider| provider.id == id)
                    .is_some_and(|provider| {
                        provider.base_url == owned.base_url
                            && provider.api == owned.api
                            && provider.credential == owned.credential
                    }),
                GatewayError::Conflict(
                    "stop managed Joshua before removing its connection or changing its endpoint, protocol or credentials",
                ),
            )?;
        }
        // Last of the checks, so nothing it changes is left unsaved by a
        // later refusal.
        let also = also(&store)?;
        let programs_changed =
            settings.program_directories != store.state.settings.program_directories;
        // Revocation also stops already-running inference and coding backends.
        let running = self.running.lock().map_err(poisoned("run"))?;
        for thread in &store.state.threads {
            let provider_changed = thread.model.as_ref().is_some_and(|key| {
                let previous = store
                    .state
                    .settings
                    .providers
                    .iter()
                    .find(|p| p.id == key.provider);
                settings.providers.iter().find(|p| p.id == key.provider) != previous
            });
            let current = store
                .state
                .settings
                .backends
                .iter()
                .find(|b| b.serves(thread.backend, thread.acp_agent.as_deref()));
            // A runtime given program directories holds the old mounts.
            let backend_changed = thread.backend != CodingBackend::Native
                && (settings
                    .backends
                    .iter()
                    .find(|b| b.serves(thread.backend, thread.acp_agent.as_deref()))
                    != current
                    || (programs_changed && holds_programs(current, &thread.grant)));
            if (provider_changed || backend_changed)
                && let Some(token) = running.get(&thread.id)
            {
                token.cancel();
            }
        }
        drop(running);
        settings.revision += 1;
        write_settings(&store, &settings)?;
        // Endpoint/credential changes invalidate any facts from the previous source.
        let old = store.state.settings.providers.clone();
        store.state.catalogs.retain(|c| {
            settings
                .providers
                .iter()
                .any(|p| p.id == c.provider && old.contains(p))
        });
        store.state.messengers =
            Self::messenger_statuses(&store.state.messengers, &settings.messengers);
        let previous = std::mem::replace(&mut store.state.settings, *settings);
        store.state.mcp_servers = mcp_servers;
        let mut events = vec![EventKind::SettingsChanged];
        events.extend(also(&mut store));
        store.persist_all(events)?;
        self.stop_changed_mcp(
            &previous.mcp_servers,
            &store.state.settings.mcp_servers,
            programs_changed,
        )?;
        drop(store);
        // Background commands given a directory that was removed stop.
        self.grants_changed()?;
        self.publish_messengers()?;
        Ok(Reply::Ok)
    }
    async fn send(
        &self,
        id: Id,
        text: String,
        attachments: Vec<a206_core::TextAttachment>,
        images: Vec<a206_core::ImageAttachment>,
        work_item: Option<Id>,
        ticket: Option<ticket_work::TicketTurn<'_>>,
    ) -> Result<Reply> {
        check(
            images.len() <= MAX_IMAGES,
            GatewayError::Invalid("attach at most four images"),
        )?;
        // Credential-shaped text in any attachment, whoever read it, never
        // reaches the stored conversation or a model (RUN-074a).
        let attachments: Vec<a206_core::TextAttachment> = attachments
            .into_iter()
            .map(|mut attachment| {
                let text = std::mem::take(&mut attachment.text);
                attachment.text = crate::attach::redact(text, &mut attachment.redacted);
                attachment
            })
            .collect();
        // Every image must still be stored exactly as staged.
        if !images.is_empty() {
            let (store, staged) = (self.images.clone(), images.clone());
            tokio::task::spawn_blocking(move || {
                staged
                    .iter()
                    .try_for_each(|image| store.read(image).map(drop))
            })
            .await??;
        }
        let image_size: usize = images.iter().map(|i| i.name.len() + 256).sum();
        check(
            attachments.len() <= 8,
            GatewayError::Invalid("attach at most eight text documents"),
        )?;
        let attachment_size: usize = attachments.iter().map(|a| a.text.len()).sum();
        // What is stored besides the text: names and where each was read.
        let attachment_metadata: usize = attachments.iter().map(crate::attach::metadata_size).sum();
        check(
            text.len() + attachment_size <= 128 * 1024,
            GatewayError::Invalid("message and attachments exceed 128 KiB"),
        )?;
        for attachment in &attachments {
            check(
                !attachment.name.is_empty()
                    && attachment.name.len() <= 255
                    && !attachment.name.chars().any(char::is_control),
                GatewayError::Invalid("invalid attachment name"),
            )?;
            check(
                !attachment.text.contains('\0'),
                GatewayError::Invalid("only UTF-8 text attachments are supported"),
            )?;
            if let Some(path) = &attachment.path {
                check(
                    !path.path.is_empty()
                        && path.path.len() <= crate::attach::MAX_PATH
                        && !path.path.chars().any(char::is_control),
                    GatewayError::Invalid("invalid attachment path"),
                )?;
            }
            check(
                attachment.redacted.len() <= 64
                    && attachment.redacted.iter().all(|kind| kind.len() <= 64),
                GatewayError::Invalid("invalid attachment"),
            )?;
        }
        check(
            (!text.trim().is_empty() || !attachments.is_empty() || !images.is_empty())
                && text.len() <= 128 * 1024,
            GatewayError::Invalid("message must be 1–131072 bytes"),
        )?;
        // Before the message is stored, so a folder that cannot be granted
        // refuses the message rather than reaching a model that cannot read
        // it. The grant stays if the run is refused later: the user chose
        // the folder for this conversation.
        self.grant_attached_folders(id, &attachments)?;
        let (token, selection, thread, prompt, backend, programs, workspace, root) = {
            let mut store = self.lock()?;
            // Admit the message only with room for it and for the
            // run's first round, which applies the same bound, so an
            // accepted message is never left without a reply for lack
            // of storage.
            check(
                store.remaining()?
                    >= text.len()
                        + attachment_size
                        + attachment_metadata
                        + image_size
                        + MESSAGE_OVERHEAD
                        + run::NEXT_ROUND,
                GatewayError::HistoryFull,
            )?;
            // A ticket's brief is admitted only while the ticket is still
            // Active, or in review, for its agent in this conversation,
            // checked under the lock a move away is written under.
            if let Some(turn) = &ticket {
                let agent = turn.agent;
                let current = tickets::stored(&store, turn.ticket)?.ticket;
                check(
                    matches!(
                        current.status,
                        a206_core::tickets::TicketStatus::Active
                            | a206_core::tickets::TicketStatus::Review
                    ) && current.assignee == a206_core::tickets::Party::Agent(agent.to_owned())
                        && current.conversations.get(agent) == Some(&id),
                    GatewayError::TicketMoved("the ticket moved before its run began"),
                )?;
                // Refused early too once a shutdown began; checked again
                // as the run is registered.
                check(
                    !self
                        .admission
                        .lock()
                        .map_err(poisoned("gateway admission"))?
                        .shutting_down,
                    GatewayError::Draining,
                )?;
                // News is sent once: if it was steered into a run that
                // began meanwhile, this message is not sent again.
                check(
                    store.wakes_pending(&turn.news)?,
                    GatewayError::TicketMoved("the ticket's news was already sent"),
                )?;
            }
            let sent = ticket.as_ref().map_or(&[][..], |turn| &turn.news[..]);
            // Images never sent are removed under this lock, so one
            // still present now stays once the message refers to it.
            if let Some(gone) = images.iter().find(|i| !self.images.exists(&i.digest)) {
                return Err(crate::images::ImageError::Missing {
                    digest: gone.digest.clone(),
                }
                .into());
            }
            let current = store.thread(id)?;
            // A compaction holds the conversation without a run that ends
            // in an outcome; told apart, so a ticket's brief waits for it.
            check(current.compacting.is_none(), GatewayError::Compacting)?;
            check(!current.state.is_active(), GatewayError::Busy)?;
            // An agent converses only where it is staffed (AGT-031).
            staffing::check_staffed(
                &store.state,
                current,
                &store.root.join(a206_core::agents::DIRECTORY),
            )?;
            // Nor once it has used its day's tokens there (AUTH-052).
            staffing::check_day_budget(&store, current)?;
            // It runs with what its agent holds now (AGT-006), installed
            // only once the run is admitted below.
            let granted = staffing::grant_for_run(
                &store.state,
                &store.root.join(a206_core::agents::DIRECTORY),
                current,
            );
            // An ACP agent runs under its own sign-in on a model it
            // chooses; everything else runs on a selected provider model.
            let selection = if current.backend == CodingBackend::Acp {
                None
            } else {
                Some(native_model(&store.state, current)?)
            };
            if !images.is_empty()
                && let Some((_, info)) = &selection
            {
                // An unreported capability is left to the provider,
                // whose refusal reaches the client.
                check(
                    info.image_input != Some(false),
                    GatewayError::Invalid(
                        "the selected model's API reports that it does not accept images",
                    ),
                )?;
            }
            let prompt = store
                .state
                .settings
                .prompts
                .iter()
                .find(|p| p.mode == current.mode)
                .map(|p| p.prompt.clone())
                // Operate and Manage have no prompt among settings saved
                // before they existed; they take their default.
                .or_else(|| {
                    current
                        .mode
                        .agent_only()
                        .then(|| current.mode.default_prompt().to_owned())
                })
                .ok_or(GatewayError::Invalid("mode prompt missing"))?;
            let prompt = with_profile(prompt, current);
            let backend = match (&selection, current.backend) {
                (_, CodingBackend::Native) => None,
                (None, _) => Some(
                    crate::backends::validate_acp_selection(
                        &store.state.settings.backends,
                        current,
                    )?
                    .clone(),
                ),
                (Some((config, _)), _) => {
                    let backend = store
                        .state
                        .settings
                        .backends
                        .iter()
                        .find(|b| b.serves(current.backend, current.acp_agent.as_deref()))
                        .cloned()
                        .ok_or(GatewayError::Invalid("coding backend is not configured"))?;
                    crate::backends::validate_selection(config, current, &backend)?;
                    Some(backend)
                }
            };
            let programs = match &backend {
                Some(backend) if backend.program_directories => {
                    store.state.settings.program_directories.clone()
                }
                _ => vec![],
            };
            let workspace = current
                .project
                .and_then(|id| store.state.projects.iter().find(|p| p.id == id))
                .map(|p| PathBuf::from(&p.root));
            let workspace_trusted = current
                .project
                .is_none_or(|project| trust::is_project_trusted(&store, project));
            let programs = if workspace_trusted { programs } else { vec![] };
            let root = store.root.clone();
            let previous = (work_item.is_some() || ticket.is_some())
                .then(|| store.thread(id).cloned())
                .transpose()?;
            let thread = store.thread_mut(id)?;
            let origin = Id::new_v4();
            let started = a206_core::now_millis();
            thread.messages.push(Message {
                id: origin,
                role: Role::User,
                text,
                attachments,
                images,
                at: now(),
                backend: thread.backend,
                tool_calls: vec![],
                compaction: None,
                reasoning: String::new(),
                reasoning_shortened: false,
                // The run this message starts (RUN-083).
                timing: Some(a206_core::Timing::starting(started)),
            });
            // A coding backend's run is one request, saved with admission
            // so no later write can fail between them (RUN-082).
            thread.model_started = backend.as_ref().map(|_| started);
            thread.state = RunState::Running;
            thread.updated_at = now();
            thread.stopped_by_lock = false;
            thread.backend_activity = None;
            thread.error = None;
            thread.backend_path_failure = None;
            // The previous run's cost is not this run's.
            thread.run_usage = None;
            let replaced_grant = granted.map(|grant| staffing::swap_grant(thread, grant));
            // An agent that may start helpers now and never had its helper
            // models set gets them once, as a new conversation does
            // (RUN-058): turned on since, or started before helpers.
            if replaced_grant.is_some() {
                staffing::set_helper_models_once(thread, &root.join(a206_core::agents::DIRECTORY));
            }
            let mut copy = thread.clone();
            if !workspace_trusted {
                a206_core::trust::restrict_capabilities(&mut copy.grant.capabilities);
            }
            if let Some(item) = work_item {
                let work = store
                    .state
                    .work_items
                    .iter()
                    .find(|work| work.id == item)
                    .ok_or(GatewayError::NotFound("work item not found"))?;
                check(
                    work.thread == Some(id) && !work.brief_admitted,
                    GatewayError::Conflict("work item brief was already admitted or unlinked"),
                )?;
            }
            // A subagent run its parent reserved is cancelled with it.
            let token = match delegation::admit(self, id) {
                Ok(token) => token,
                Err(error) => {
                    if let Some(previous) = previous {
                        *store.thread_mut(id)? = previous;
                    } else if let Some(grant) = replaced_grant {
                        // A refused run gains nothing a later save could keep.
                        staffing::swap_grant(store.thread_mut(id)?, grant);
                    }
                    return Err(error);
                }
            };
            self.origins
                .lock()
                .map_err(poisoned("run"))?
                .insert(id, origin);
            // The ticket's run is this one, known by its first message, so
            // a later move of the ticket stops it and no run after it.
            if let Some(turn) = &ticket {
                self.ticket_run_admitted(turn.ticket, id, origin)?;
            }
            let admitted = (|| -> Result<()> {
                // A ticket's message is gateway-started work: none begins
                // once a shutdown has begun. Checked after the run's token
                // is registered, so a shutdown either sees the run and
                // cancels it, or is seen here.
                if ticket.is_some()
                    && self
                        .admission
                        .lock()
                        .map_err(poisoned("gateway admission"))?
                        .shutting_down
                {
                    return Err(GatewayError::Draining);
                }
                if backend.is_none() {
                    self.open_steering(id)?;
                }
                if let Some(item) = work_item {
                    store
                        .state
                        .work_items
                        .iter_mut()
                        .find(|work| work.id == item)
                        .ok_or(GatewayError::NotFound("work item not found"))?
                        .brief_admitted = true;
                }
                store.persist_sending(Some(EventKind::ThreadChanged { id }), sent)?;
                Ok(())
            })();
            if let Err(error) = admitted {
                if let Some(item) = work_item
                    && let Some(work) = store
                        .state
                        .work_items
                        .iter_mut()
                        .find(|work| work.id == item)
                {
                    work.brief_admitted = false;
                }
                if let Some(previous) = previous {
                    *store.thread_mut(id)? = previous;
                } else if let Some(grant) = replaced_grant {
                    staffing::swap_grant(store.thread_mut(id)?, grant);
                }
                // The thread stays as last saved: no run to cancel or steer.
                self.withdraw(id);
                return Err(error);
            }
            (
                token, selection, copy, prompt, backend, programs, workspace, root,
            )
        };
        let Some(backend) = backend else {
            // Invariant: only an ACP agent runs without a selected model,
            // and it always has a backend.
            let Some((config, info)) = selection else {
                unreachable!("a native run always has a provider selection");
            };
            let ended = self
                .native_run(&run::Native {
                    thread: id,
                    config,
                    info,
                    prompt,
                    root,
                    cancel: token.clone(),
                })
                .await;
            let origin = self.end_run(id)?;
            self.expire_approvals(id)?;
            let mut store = self.lock()?;
            let thread = store.thread_mut(id)?;
            run::settle_unfinished(thread);
            finish_turn(thread, origin);
            match ended {
                run::Ended::Complete { last, total } => {
                    thread.usage = Some(last);
                    thread.run_usage = Some(total);
                    thread.state = RunState::Complete;
                }
                run::Ended::Failed(error) => fail_run(thread, id, &error),
                run::Ended::Cancelled => thread.state = RunState::Cancelled,
            }
            // After the outcome: the run never read these.
            self.settle_steering(thread)?;
            // A pause holds a run; with the run over there is
            // nothing left to hold.
            thread.paused = false;
            thread.held = false;
            thread.updated_at = now();
            let thread = thread.clone();
            store.persist(Some(EventKind::RunEnded {
                thread: id,
                state: thread.state.clone(),
            }))?;
            self.settle_ticket_run(&mut store, &thread);
            return Ok(Reply::Thread(Box::new(thread)));
        };
        let (sender, mut progress) = tokio::sync::mpsc::channel(32);
        let dispatched = Arc::<std::sync::atomic::AtomicUsize>::default();
        let operation = async {
            // Only the answered message's images are sent, so only
            // they are read; as for native rounds, one changed or
            // removed since it was attached is reported, not sent.
            let images = match crate::backends::answered(&thread) {
                Some(message) if !message.images.is_empty() => {
                    let (images, message, info) = (
                        self.images.clone(),
                        message.clone(),
                        selection.as_ref().map(|(_, info)| info.clone()),
                    );
                    tokio::task::spawn_blocking(move || match &info {
                        Some(info) => {
                            crate::provider::ImageData::load_message(&images, &message, info)
                        }
                        // An ACP agent reports image support itself; the
                        // ACP client leaves them out when it does not.
                        None => crate::provider::ImageData::load_any(&images, &message),
                    })
                    .await??
                }
                _ => crate::provider::ImageData::default(),
            };
            let embedded = match selection.as_ref() {
                Some((config, _)) => self.embedded_joshua_for_provider(config.id).await?,
                None => None,
            };
            Ok::<_, GatewayError>(
                crate::backends::complete(crate::backends::Run {
                    selection: selection.as_ref().map(|(config, info)| {
                        crate::backends::Selection {
                            config,
                            info,
                            dispatched: dispatched.clone(),
                            embedded: embedded.clone(),
                        }
                    }),
                    thread: &thread,
                    prompt: &prompt,
                    images: &images,
                    backend: &backend,
                    workspace: workspace.as_deref(),
                    state_root: &root,
                    programs: &programs,
                    progress: sender,
                    cancel: token.clone(),
                })
                .await?,
            )
        };
        let mut operation = Box::pin(operation);
        let mut progress_open = true;
        // Its request began when the run was admitted.
        let mut partial = PartialReply {
            started: thread.model_started.unwrap_or_else(a206_core::now_millis),
            ..PartialReply::default()
        };
        let mut activity_count = 0;
        let result = loop {
            let due = partial.due();
            tokio::select! {
                result = &mut operation => break (!token.is_cancelled()).then_some(result),
                _ = tokio::time::sleep_until(due.unwrap_or_else(tokio::time::Instant::now)), if due.is_some() => {
                    let mut store = self.lock()?;
                    partial.publish(&mut store, id)?;
                }
                update = progress.recv(), if progress_open => {
                    let Some(update) = update else { progress_open = false; continue; };
                    if let crate::backends::Progress::Activity(title) = update {
                        if activity_count < 128 {
                            activity_count += 1;
                            let mut store = self.lock()?;
                            store.thread_mut(id)?.backend_activity = Some(title.clone());
                            store.persist(Some(EventKind::BackendActivity { thread: id, title }))?;
                        }
                    } else if partial.update(update) {
                        let mut store = self.lock()?;
                        partial.publish(&mut store, id)?;
                    }
                }
            }
        };
        // External cancellation returns only after the proxy closes and
        // the isolated process group is killed and its root reaped.
        drop(operation);
        // Text sent before the run ended still belongs to its reply.
        while let Ok(update) = progress.try_recv() {
            partial.update(update);
        }
        let origin = self.end_run(id)?;
        let mut store = self.lock()?;
        // Tokens are counted against the agent's day whoever bills them.
        if let Some(Ok((_, usage))) = &result {
            staffing::count_day_tokens(&store, id, usage)?;
        }
        let thread = store.thread_mut(id)?;
        // A backend reports one total for its whole run; a run that
        // ended without one counts once if it reached the provider.
        match &result {
            Some(Ok((_, usage))) => match &selection {
                Some((config, _)) => thread.usage_total.record(config.id, usage),
                // An ACP agent bills its own account; what it reports is
                // not an Agent 206 provider's cost.
                None => thread.usage_total.record_incomplete(),
            },
            _ if dispatched.load(std::sync::atomic::Ordering::Relaxed) > 0 => {
                thread.usage_total.record_incomplete()
            }
            _ => {}
        }
        thread.model_started = None;
        match result {
            Some(Ok((text, usage))) => {
                // A backend's one total spans its tool use too, so it is
                // no measure of output speed (RUN-084).
                partial.finish(thread, text, None, None);
                // A backend reports one total for its whole run.
                thread.run_usage = Some(usage.clone());
                thread.usage = Some(usage);
                thread.state = RunState::Complete;
            }
            Some(Err(e)) => {
                // Partial text stays visible, followed by the failure;
                // the run is Failed, never Complete.
                partial.end(thread);
                fail_run(thread, id, &e);
            }
            None => {
                partial.end(thread);
                thread.state = RunState::Cancelled;
            }
        }
        finish_turn(thread, origin);
        thread.updated_at = now();
        let thread = thread.clone();
        store.persist(Some(EventKind::RunEnded {
            thread: id,
            state: thread.state.clone(),
        }))?;
        self.settle_ticket_run(&mut store, &thread);
        Ok(Reply::Thread(Box::new(thread)))
    }

    async fn handle(&self, command: Command) -> Result<Reply> {
        match command {
            Command::GatewayStatus => {
                let (accepting_work, active_background) = {
                    let admission = self
                        .admission
                        .lock()
                        .map_err(poisoned("gateway admission"))?;
                    // Include admitted in-flight requests (e.g. a Send validating
                    // images before run registration) alongside background turns
                    // and outbound deliveries so graceful restart never treats
                    // work in preparation as idle.
                    (
                        Some(!admission.closed()),
                        admission.background.saturating_add(admission.active),
                    )
                };
                let stored_pairing = {
                    self.pairing
                        .lock()
                        .map_err(poisoned("pairing"))?
                        .as_ref()
                        .map(|p| (p.order, p.pairing.clone()))
                };
                let vault_paired = match stored_pairing {
                    None => Some(false),
                    Some((order, pairing)) => {
                        let root = { self.lock()?.root.clone() };
                        match tokio::time::timeout(
                            std::time::Duration::from_millis(500),
                            provider::verify_pairing(&root, &pairing),
                        )
                        .await
                        {
                            Ok(Ok(_anchor)) => Some(true),
                            // Only drop the anchor when the broker explicitly rejects
                            // the pairing (e.g., vault locked or pairing voided).
                            // Transient connect/IO errors or timeouts must preserve
                            // the live anchor so in-flight requests are not disrupted.
                            Ok(Err(provider::ProviderError::Broker(
                                a206_broker::ClientError::Broker(_),
                            ))) => {
                                let mut slot = self.pairing.lock().map_err(poisoned("pairing"))?;
                                if slot.as_ref().is_some_and(|p| p.order == order) {
                                    *slot = None;
                                }
                                Some(false)
                            }
                            Ok(Err(_)) | Err(_) => None,
                        }
                    }
                };
                Ok(Reply::Gateway(GatewayInfo {
                    pid: std::process::id(),
                    version: env!("CARGO_PKG_VERSION").into(),
                    protocol: a206_protocol::VERSION,
                    uptime_seconds: self.started.elapsed().as_secs(),
                    data_dir: self.lock()?.root.display().to_string(),
                    active_runs: self.running.lock().map_err(poisoned("run"))?.len(),
                    active_downloads: self.downloads.lock().map_err(poisoned("download"))?.len(),
                    accepting_work,
                    vault_paired,
                    tool_defaults: true,
                    build: Some(a206_core::BUILD_ID.into()),
                    active_background,
                    identity: self.identity,
                    model_sources: true,
                    executable_replaced: a206_sandbox::executable_replaced(),
                    pushes: true,
                }))
            }
            Command::Snapshot => Ok(Reply::Snapshot(Box::new(self.client_snapshot()?))),
            Command::PairBroker { pairing } => {
                let order = self
                    .pair_requests
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                // A retried delivery must keep the anchor the broker voids the
                // pairing without, but is still checked against the broker.
                let retry = self
                    .pairing
                    .lock()
                    .map_err(poisoned("pairing"))?
                    .as_ref()
                    .is_some_and(|paired| paired.pairing == pairing);
                let root = self.lock()?.root.clone();
                let verified = provider::verify_pairing(&root, &pairing).await;
                if retry {
                    // The extra connection is not the anchor, so dropping it
                    // leaves the pairing intact.
                    // A failed check is reported, but only the broker voids a
                    // pairing: a transient failure must not drop a good anchor.
                    verified?;
                    return Ok(Reply::Ok);
                }
                let anchor = verified?;
                {
                    let mut current = self.pairing.lock().map_err(poisoned("pairing"))?;
                    if current.as_ref().is_some_and(|paired| paired.order > order) {
                        // A newer pairing arrived meanwhile; this one is superseded.
                        return Ok(Reply::Ok);
                    }
                    // Replacing the old anchor closes it; its pairing is already superseded.
                    *current = Some(Paired {
                        pairing,
                        _anchor: anchor,
                        order,
                    });
                }
                // Discovery that failed for want of a pairing may retry now.
                self.refreshed
                    .lock()
                    .map_err(poisoned("catalog refresh"))?
                    .clear();
                self.paired.notify_one();
                self.pairings
                    .send_modify(|count| *count = count.wrapping_add(1));
                Ok(Reply::Ok)
            }
            Command::JoshuaStatus => {
                let mut manager = self.joshua.lock().await;
                let status = manager.status()?;
                if !manager.is_running() {
                    self.clear_managed_joshua()?;
                }
                Ok(Reply::Text(status))
            }
            Command::StartJoshua {
                label,
                model_file,
                port,
                remote,
            } => {
                let root = self.lock()?.root.clone();
                let mut manager = self.joshua.lock().await;
                manager.status()?;
                if !manager.is_running() {
                    self.clear_managed_joshua()?;
                }
                let provider = manager
                    .start(label, model_file, port, remote, &root)
                    .await?;
                let id = provider.id;
                let persisted = (|| -> Result<()> {
                    let mut store = self.lock()?;
                    store.state.settings.providers.push(provider);
                    store.state.managed_joshua_provider = Some(id);
                    store.state.settings.revision += 1;
                    store.persist(Some(EventKind::SettingsChanged))?;
                    Ok(())
                })();
                if let Err(error) = persisted {
                    // The persistence failure is the one reported; a failed
                    // rollback is recorded rather than replacing it.
                    if let Err(stop) = manager.stop().await {
                        crate::error::handle("stop_joshua", &stop);
                    }
                    return Err(error);
                }
                Ok(Reply::Text(format!(
                    "Joshua started. Refresh the new connection to discover its models. Provider: {id}"
                )))
            }
            Command::StopJoshua => {
                let mut manager = self.joshua.lock().await;
                manager.stop().await?;
                self.clear_managed_joshua()?;
                Ok(Reply::Ok)
            }
            Command::SaveJoshuaInstance { config } => self.save_joshua_instance(config).await,
            Command::DeleteJoshuaInstance { id } => self.delete_joshua_instance(id).await,
            Command::StartJoshuaInstance { id } => self.start_joshua_instance(id).await,
            Command::StopJoshuaInstance { id } => self.stop_joshua_instance(id).await,
            Command::RestartJoshuaInstance { id } => self.restart_joshua_instance(id).await,
            Command::RefreshJoshuaInstance { id } => self.refresh_joshua_instance(id).await,
            Command::InstallJoshua { id, update } => self.install_joshua(id, update).await,
            Command::LoadJoshuaModel {
                instance_id,
                model,
                n_ctx,
            } => self.load_joshua_model(instance_id, model, n_ctx).await,
            Command::UnloadJoshuaModel {
                instance_id,
                model_id,
            } => self.unload_joshua_model(instance_id, model_id).await,
            Command::DeleteJoshuaModel { instance_id, path } => {
                self.delete_joshua_model(instance_id, path).await
            }
            Command::JoshuaOptions => Ok(Reply::JoshuaOptions(Box::new(
                crate::joshua::option_catalog(),
            ))),
            Command::DetectCodingAgent { kind, agent } => {
                let state_root = self.lock()?.root.clone();
                let found = tokio::task::spawn_blocking(move || {
                    crate::backends::detect(kind, agent.as_deref(), &state_root)
                })
                .await
                .map_err(|_| crate::backends::BackendError::Poisoned)?;
                Ok(Reply::DetectedCodingAgent(found))
            }
            Command::StartBackendLogin { agent } => {
                let (state_root, backend) = {
                    let store = self.lock()?;
                    let backend = store
                        .state
                        .settings
                        .backends
                        .iter()
                        .find(|b| b.serves(CodingBackend::Acp, Some(&agent)))
                        .cloned()
                        .ok_or_else(|| {
                            crate::backends::BackendError::UnknownAgent(agent.clone())
                        })?;
                    (store.root.clone(), backend)
                };
                let reservation = loop {
                    let wait = {
                        let mut logins = self
                            .backend_logins
                            .lock()
                            .map_err(poisoned("backend logins"))?;
                        logins.prune_expired();
                        if let Some(existing) = logins.running_for(&agent) {
                            let mut state = existing.state();
                            state.existing = true;
                            return Ok(Reply::BackendLogin(state));
                        }
                        if let Some(notify) = logins.starting.get(&agent).cloned() {
                            Some(notify.notified_owned())
                        } else {
                            let notify = Arc::new(tokio::sync::Notify::new());
                            logins.starting.insert(agent.clone(), notify.clone());
                            break BackendLoginReservation {
                                logins: self.backend_logins.clone(),
                                agent: agent.clone(),
                                notify,
                            };
                        }
                    };
                    if let Some(notified) = wait {
                        notified.await;
                    }
                };
                // Keep a background-work guard alive for the session's full
                // lifetime (including cleanup) so graceful restart waits for it.
                let bg_guard = self.track_background_work()?;
                let started =
                    crate::backends::start_login_session(&state_root, &backend, bg_guard).await?;
                {
                    let mut logins = self
                        .backend_logins
                        .lock()
                        .map_err(poisoned("backend logins"))?;
                    logins.prune_expired();
                    logins.sessions.insert(started.id(), started.clone());
                }
                drop(reservation);
                Ok(Reply::BackendLogin(started.state()))
            }
            Command::BackendLoginStatus { session } => {
                let found = {
                    let mut logins = self
                        .backend_logins
                        .lock()
                        .map_err(poisoned("backend logins"))?;
                    logins.prune_expired();
                    logins.sessions.get(&session).cloned()
                }
                .ok_or(GatewayError::NotFound("sign-in session not found"))?;
                Ok(Reply::BackendLogin(found.state()))
            }
            Command::SendBackendLoginInput { session, input } => {
                let found = {
                    let logins = self
                        .backend_logins
                        .lock()
                        .map_err(poisoned("backend logins"))?;
                    logins.sessions.get(&session).cloned()
                }
                .ok_or(GatewayError::NotFound("sign-in session not found"))?;
                tracing::debug!(%session, bytes = input.len(), "sending input to backend login session");
                found.send_input(input).await?;
                Ok(Reply::BackendLogin(found.state()))
            }
            Command::CancelBackendLogin { session } => {
                let found = {
                    let logins = self
                        .backend_logins
                        .lock()
                        .map_err(poisoned("backend logins"))?;
                    logins.sessions.get(&session).cloned()
                }
                .ok_or(GatewayError::NotFound("sign-in session not found"))?;
                found.cancel_and_wait().await;
                Ok(Reply::BackendLogin(found.state()))
            }
            Command::SearchModelHub { query, limit } => {
                let hub = crate::hub::HubClient::default_hub()?;
                let results = hub.search_gguf_models(&query, limit).await?;
                Ok(Reply::HubModels(results))
            }
            Command::ListHubModelFiles { repo_id } => {
                let hub = crate::hub::HubClient::default_hub()?;
                let files = hub.list_gguf_files(&repo_id).await?;
                Ok(Reply::HubFiles(files))
            }
            Command::DownloadHubModel {
                instance_id,
                repo_id,
                file_path,
            } => {
                self.download_hub_model(instance_id, repo_id, file_path)
                    .await
            }
            Command::ListOpenFaceMirrors => {
                let client = crate::openface::OpenFaceClient::default_mirror()?;
                let mirrors = client.list_mirrors().await?;
                Ok(Reply::OpenFaceMirrors(mirrors))
            }
            Command::SearchModelSource {
                source,
                query,
                limit,
                mirror,
            } => {
                let results = match source {
                    ModelSource::HuggingFace => {
                        let hub = crate::hub::HubClient::default_hub()?;
                        hub.search_gguf_models(&query, limit).await?
                    }
                    ModelSource::OpenFace => {
                        let client =
                            crate::openface::OpenFaceClient::for_mirror(mirror.as_deref())?;
                        client.search_gguf_models(&query, limit).await?
                    }
                };
                Ok(Reply::HubModels(results))
            }
            Command::ListModelSourceFiles {
                source,
                repo_id,
                mirror,
            } => {
                let files = match source {
                    ModelSource::HuggingFace => {
                        let hub = crate::hub::HubClient::default_hub()?;
                        hub.list_gguf_files(&repo_id).await?
                    }
                    ModelSource::OpenFace => {
                        let client =
                            crate::openface::OpenFaceClient::for_mirror(mirror.as_deref())?;
                        client.list_gguf_files(&repo_id).await?
                    }
                };
                Ok(Reply::HubFiles(files))
            }
            Command::DownloadModelFiles {
                instance_id,
                source,
                repo_id,
                file_paths,
                group_label,
                mirror,
            } => {
                self.download_model_files(
                    instance_id,
                    source,
                    repo_id,
                    file_paths,
                    group_label,
                    mirror,
                )
                .await
            }
            Command::Events { after } => Ok(Reply::Events(self.lock()?.events(after)?)),
            Command::SaveSettings(settings) => self.save_settings(settings),
            Command::PreviewImport { source } => {
                self.preview_import(a206_core::imports::Tool::RustyClaw, &source)
                    .await
            }
            Command::PreviewSourceImport { tool, source } => {
                self.preview_import(tool, &source).await
            }
            Command::ApplyImport { review, selection } => {
                self.apply_import(review, selection).await
            }
            Command::ConnectMessenger { name } => self.connect_messenger(&name, true),
            Command::DisconnectMessenger { name } => self.connect_messenger(&name, false),
            Command::SendTestMessage { destination } => {
                self.outbox()
                    .send(&destination, a206_core::messengers::TEST_MESSAGE)
                    .await?;
                Ok(Reply::Ok)
            }
            Command::RefreshCatalog { provider } => {
                let config = self
                    .lock()?
                    .state
                    .settings
                    .providers
                    .iter()
                    .find(|p| p.id == provider)
                    .cloned()
                    .ok_or(GatewayError::NotFound("provider not configured"))?;
                let root = self.lock()?.root.clone();
                let pairing = self.pairing()?;
                let broker = provider::Broker {
                    root: &root,
                    pairing: pairing.as_ref(),
                };
                let embedded = self.embedded_joshua_for_provider(provider).await?;
                let catalog = provider::catalog_with(&config, broker, embedded.as_ref()).await?;
                let mut store = self.lock()?;
                check(
                    store.state.settings.providers.contains(&config),
                    GatewayError::Conflict("provider configuration changed during refresh"),
                )?;
                store.state.catalogs.retain(|c| c.provider != provider);
                store.state.catalogs.push(catalog.clone());
                store.persist(Some(EventKind::CatalogChanged { provider }))?;
                Ok(Reply::Catalog(catalog))
            }
            Command::CreateThread { title, mode } => {
                check(
                    !title.trim().is_empty() && title.len() <= 512,
                    GatewayError::Invalid("thread title must be 1–512 bytes"),
                )?;
                not_agent_only(mode)?;
                let mut thread = threads::new_thread(title, mode);
                let mut store = self.lock()?;
                // Standalone conversations have no attached project, so grant
                // only project-independent capabilities from the mode defaults.
                thread.grant.capabilities = store
                    .state
                    .settings
                    .default_capabilities_for(mode)
                    .into_iter()
                    .filter(|c| {
                        matches!(
                            c,
                            Capability::ReadHarness | Capability::Network | Capability::Web
                        )
                    })
                    .collect();
                let budget = store.state.settings.default_tool_budget;
                thread.tool_budget = if (1..=ToolBudget::MAX).contains(&budget.rounds)
                    && (1..=ToolBudget::MAX).contains(&budget.tool_calls)
                    && budget.tokens != Some(0)
                {
                    budget
                } else {
                    ToolBudget::default()
                };
                let preferred_model = store
                    .state
                    .settings
                    .default_model
                    .clone()
                    .filter(|model| validate_model(&store.state, model).is_ok())
                    .or_else(|| {
                        let mut candidates: Vec<(u64, usize, &ModelKey)> = store
                            .state
                            .threads
                            .iter()
                            .enumerate()
                            .filter_map(|(idx, t)| {
                                let model = t.model.as_ref()?;
                                let recency = t.messages.last().map_or(0, |m| m.at);
                                Some((recency, idx, model))
                            })
                            .collect();
                        candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
                        candidates.into_iter().find_map(|(_, _, model)| {
                            validate_model(&store.state, model)
                                .ok()
                                .map(|()| model.clone())
                        })
                    });
                if let Some(model) = preferred_model {
                    thread.grant.models.insert(model.clone());
                    thread.model = Some(model);
                }
                store.state.threads.push(thread.clone());
                store.persist(Some(EventKind::ThreadCreated { id: thread.id }))?;
                Ok(Reply::Thread(Box::new(thread)))
            }
            Command::SetAcpCwd { thread: id, cwd } => {
                let cwd = validate_acp_cwd(cwd)?;
                let mut store = self.lock()?;
                store.thread_mut(id)?.acp_cwd = cwd;
                store.persist(Some(EventKind::ThreadChanged { id }))?;
                Ok(Reply::Ok)
            }
            Command::SetSubagentModel { id, model, allowed } => {
                let mut store = self.lock()?;
                if allowed {
                    validate_model(&store.state, &model)?;
                }
                let thread = store.thread_mut(id)?;
                // The user chose its helper models: no default replaces
                // their choice later (RUN-058).
                thread.helper_models_set = true;
                if allowed {
                    thread.subagent_models.insert(model.clone());
                    thread.grant.models.insert(model.clone());
                } else {
                    thread.subagent_models.remove(&model);
                    if thread.model.as_ref() != Some(&model) {
                        thread.grant.models.remove(&model);
                    }
                }
                if !allowed {
                    let running = self.running.lock().map_err(poisoned("run"))?;
                    for child in store.state.threads.iter().filter(|child| {
                        child.parent == Some(id) && child.model.as_ref() == Some(&model)
                    }) {
                        if let Some(token) = running.get(&child.id) {
                            token.cancel();
                        }
                    }
                }
                store.persist(Some(EventKind::ThreadChanged { id }))?;
                Ok(Reply::Ok)
            }
            Command::RenameThread { id, title } => {
                check(
                    !title.trim().is_empty() && title.len() <= 512,
                    GatewayError::Invalid("thread title must be 1–512 bytes"),
                )?;
                let mut store = self.lock()?;
                let thread = store.thread_mut(id)?;
                thread.title = title;
                thread.updated_at = now();
                store.persist(Some(EventKind::ThreadRenamed { id }))?;
                Ok(Reply::Ok)
            }
            Command::ConfigureThread {
                id,
                mode,
                model,
                subagent_models,
            } => {
                let mut store = self.lock()?;
                // Validate only newly introduced models so changing mode on an
                // ACP thread or a thread whose previously selected model left
                // the live catalog is not blocked.
                let (existing_model, existing_subagents) = {
                    let thread = store.thread(id)?;
                    check(
                        !thread.state.is_active(),
                        GatewayError::Conflict(
                            "wait for the current response before changing its configuration",
                        ),
                    )?;
                    // An agent's conversation keeps its function's mode, and a
                    // helper the mode of the agent it works as (RUN-050).
                    check_mode_change(thread, mode)?;
                    (thread.model.clone(), thread.subagent_models.clone())
                };
                if model != existing_model
                    && let Some(key) = &model
                {
                    validate_model(&store.state, key)?;
                }
                for key in &subagent_models {
                    if !existing_subagents.contains(key) {
                        validate_model(&store.state, key)?;
                    }
                }
                let thread = store.thread_mut(id)?;
                thread.mode = mode;
                switch_model(thread, model);
                if thread.subagent_models != subagent_models {
                    // The user chose its helper models (RUN-058).
                    thread.helper_models_set = true;
                }
                thread.subagent_models = subagent_models;
                thread.grant.models = thread.subagent_models.clone();
                if let Some(model) = &thread.model {
                    thread.grant.models.insert(model.clone());
                }
                thread.grant.capabilities = thread
                    .grant
                    .capabilities
                    .intersection(&mode.ceiling())
                    .copied()
                    .collect();
                let thread = thread.clone();
                store.persist(Some(EventKind::ThreadChanged { id }))?;
                drop(store);
                self.policy_changed();
                self.grants_changed()?;
                Ok(Reply::Thread(Box::new(thread)))
            }
            Command::SetEffort { thread: id, effort } => {
                let mut store = self.lock()?;
                let thread = store.thread(id)?;
                check(
                    !thread.state.is_active(),
                    GatewayError::Conflict("wait for the response before changing effort"),
                )?;
                validate_effort(&store.state, thread.model.as_ref(), effort.as_deref())?;
                store.thread_mut(id)?.effort = effort;
                store.persist(Some(EventKind::ThreadChanged { id }))?;
                Ok(Reply::Ok)
            }
            Command::SetBackend {
                thread: id,
                backend,
                capabilities,
            } => {
                check(
                    backend != CodingBackend::Acp,
                    GatewayError::Invalid("choose which ACP agent the conversation runs"),
                )?;
                self.set_backend(id, backend, None, capabilities)
            }
            Command::SetAcpAgent {
                thread: id,
                agent,
                capabilities,
            } => self.set_backend(id, CodingBackend::Acp, Some(agent), capabilities),
            Command::Send {
                thread,
                text,
                attachments,
                images,
            } => {
                self.send(thread, text, attachments, images, None, None)
                    .await
            }
            Command::SearchMessages { query, limit } => {
                let store = self.store.lock().map_err(poisoned("store"))?;
                Ok(Reply::Messages(a206_core::search::search(
                    &store.state.threads,
                    &query,
                    limit,
                )?))
            }
            Command::Activity { before, limit } => {
                Ok(Reply::Activity(self.lock()?.activity(before, limit)?))
            }
            Command::CompactThread { thread } => self.compact_thread(thread, None).await,
            Command::CompactThreadAs { thread, operation } => {
                self.compact_thread(thread, Some(operation)).await
            }
            Command::ListTools { thread } => self.list_tools(thread).await,
            Command::SetToolPermission {
                thread,
                tool,
                permission,
            } => self.set_tool_permission(
                thread,
                // A tool named by its old name is set under its new one, so
                // the setting takes effect (RUN-054).
                a206_core::tools::current_tool_name(&tool).to_owned(),
                Some(permission.unwrap_or(ToolPermission::Deny)),
            ),
            Command::SetApprovalMode { thread, mode } => self.set_approval_mode(thread, mode),
            Command::ResetToolPermission { thread, tool } => self.set_tool_permission(
                thread,
                a206_core::tools::current_tool_name(&tool).to_owned(),
                None,
            ),
            Command::SetToolBudget { thread, budget } => self.set_tool_budget(thread, budget, None),
            Command::UpdateToolBudget {
                thread,
                budget,
                expected,
            } => self.set_tool_budget(thread, budget, Some(expected)),
            Command::ResolveApproval {
                thread,
                approval,
                digest,
                decision,
            } => self.resolve_approval(thread, approval, &digest, decision),
            Command::AnswerPrompt {
                thread,
                prompt,
                answer,
            } => {
                self.prompts.answer(thread, prompt, answer)?;
                Ok(Reply::Ok)
            }
            Command::AnswerFolderRequest {
                thread,
                request,
                answer,
            } => {
                self.folder_requests.answer(thread, request, answer)?;
                self.policy_changed();
                self.grants_changed()?;
                Ok(Reply::Ok)
            }
            Command::GrantFolder { grant } => self.grant_folder(grant),
            Command::RevokeFolder { id } => self.revoke_folder(id),
            Command::SetWorkspaceTrust {
                path,
                trusted,
                note,
            } => self.set_workspace_trust(path, trusted, note),
            Command::SettleAppRequest {
                thread,
                request,
                settle,
            } => self.settle_app_request(thread, request, settle),
            Command::CancelRun { thread } => delegation::cancel_run(self, thread),
            Command::CancelRunOf { thread, message } => {
                delegation::cancel_run_of(self, thread, message)
            }
            Command::CreateProject { name, root, create } => {
                check(
                    !name.trim().is_empty(),
                    GatewayError::Invalid("project name is required"),
                )?;
                let root = self.fence()?.workspace(&root, create)?;
                let id = Id::new_v4();
                let mut manager = threads::new_thread(format!("{name} · coordinator"), Mode::Plan);
                manager.project = Some(id);
                let project = Project {
                    id,
                    name,
                    root: root.to_string_lossy().into(),
                    manager: manager.id,
                };
                let mut store = self.lock()?;
                // Reading the web is on wherever the mode's defaults have it
                // (D-24); project access stays the user's to grant.
                manager.grant.capabilities = web_default(&store.state.settings, manager.mode);
                store.state.projects.push(project.clone());
                store.state.threads.push(manager);
                store.persist(Some(EventKind::ProjectChanged { id }))?;
                Ok(Reply::Project(project))
            }
            Command::ListFolders { path } => {
                Ok(Reply::Folders(self.fence()?.list(path.as_deref())?))
            }
            Command::CreateFolder { parent, name } => {
                Ok(Reply::Folders(self.fence()?.create(&parent, &name)?))
            }
            Command::SaveGoal {
                draft,
                expected_revision,
            } => Ok(Reply::Goal(self.save_goal(draft, expected_revision)?)),
            Command::SaveWorkItem {
                draft,
                expected_revision,
            } => Ok(Reply::WorkItem(Box::new(
                self.save_work_item(draft, expected_revision).await?,
            ))),
            Command::StartWorkItem { item } => self.start_work_item(item).await,
            Command::CreateSubagent {
                parent,
                title,
                mode,
                model,
                requested,
            } => {
                self.create_subagent(
                    parent,
                    Spawn {
                        title,
                        mode,
                        model,
                        requested,
                        profile: None,
                    },
                )
                .await
            }
            Command::CreateHelper {
                parent,
                title,
                model,
                requested,
                borrow,
            } => self.create_helper(parent, title, model, requested, borrow),
            Command::CreateProfileSubagent {
                parent,
                title,
                mode,
                model,
                requested,
                profile,
            } => {
                self.create_subagent(
                    parent,
                    Spawn {
                        title,
                        mode,
                        model,
                        requested,
                        profile: Some(profile),
                    },
                )
                .await
            }
            Command::StartTeam {
                parent,
                team,
                title,
                mode,
                model,
                requested,
            } => {
                self.start_team(
                    parent,
                    team,
                    Spawn {
                        title,
                        mode,
                        model,
                        requested,
                        profile: None,
                    },
                )
                .await
            }
            Command::Download {
                url,
                name,
                sha256,
                models_directory,
            } => {
                self.start_download(url, name, sha256, models_directory)
                    .await
            }
            Command::CancelDownload { id } => self.cancel_download(id).await,
            Command::PauseDownload { id } => self.pause_download(id).await,
            Command::ResumeDownload { id } => self.resume_download(id).await,
            Command::PauseDownloadGroup { group_id } => self.pause_download_group(group_id).await,
            Command::ResumeDownloadGroup { group_id } => self.resume_download_group(group_id).await,
            Command::CancelDownloadGroup { group_id } => self.cancel_download_group(group_id).await,
            Command::GitStatus { project } => {
                let root = self.project_root(project)?;
                Ok(Reply::Text(crate::extension_host::git_status(root).await?))
            }
            Command::StageImage { name, data } => {
                let (store, staged, images) =
                    (self.store.clone(), self.staged.clone(), self.images.clone());
                let image = tokio::task::spawn_blocking(move || {
                    stage_unsent(&store, &staged, &images, &name, &data)
                })
                .await??;
                Ok(Reply::Image(image))
            }
            Command::AttachPaths {
                thread,
                paths,
                room,
            } => self.attach_paths(thread, paths, room as usize).await,
            Command::SuggestPaths { thread, partial } => {
                let rules = self.attach_rules(thread)?;
                let found =
                    tokio::task::spawn_blocking(move || crate::attach::suggest(&rules, &partial))
                        .await??;
                Ok(Reply::PathSuggestions(found))
            }
            Command::ReadImage { digest } => {
                let images = self.images.clone();
                let data =
                    tokio::task::spawn_blocking(move || images.read_digest(&digest)).await??;
                Ok(Reply::ImageData(data))
            }
            Command::ReadDocument { project, path } => {
                let root = self.project_root(project)?;
                let text = tokio::task::spawn_blocking(move || -> Result<String> {
                    use std::io::Read;
                    let directory =
                        cap_std::fs::Dir::open_ambient_dir(root, cap_std::ambient_authority())
                            .map_err(GatewayError::Workspace)?;
                    let file = directory.open(path).map_err(GatewayError::Document)?;
                    let mut text = String::new();
                    file.take(512 * 1024 + 1)
                        .read_to_string(&mut text)
                        .map_err(GatewayError::NotText)?;
                    check(
                        text.len() <= 512 * 1024,
                        GatewayError::Invalid("text preview is limited to 512 KiB"),
                    )?;
                    Ok(text)
                })
                .await??;
                Ok(Reply::Text(text))
            }
            Command::ListFiles { project, path } => {
                let root = self.project_root(project)?;
                let entries = tokio::task::spawn_blocking(move || {
                    crate::extension_host::entries(root, &path)
                })
                .await?;
                Ok(Reply::Files(entries.map_err(GatewayError::Files)?))
            }
            Command::GitDiff {
                project,
                path,
                from,
                staged,
            } => {
                let root = self.project_root(project)?;
                let diff = crate::extension_host::diff(root, path, from, staged).await;
                Ok(Reply::Diff(diff.map_err(GatewayError::Files)?))
            }
            Command::OpenPanel {
                extension,
                panel,
                project,
                event,
            } => {
                let scope = self.user_scope(project)?;
                let view = self
                    .extensions
                    .open_panel(&extension, &panel, event, scope)
                    .await?;
                Ok(Reply::Panel(view))
            }
            Command::CallTool {
                extension,
                tool,
                args,
                project,
            } => {
                let scope = self.user_scope(project)?;
                let output = self
                    .extensions
                    .call_tool(&extension, &tool, args, scope)
                    .await?;
                Ok(Reply::Text(output.text))
            }
            Command::GrantExtension {
                extension,
                capabilities,
            } => {
                let mut store = self.lock()?;
                let plugin = store
                    .state
                    .plugins
                    .iter_mut()
                    .find(|p| p.id == extension)
                    .ok_or(GatewayError::NotFound("extension not found"))?;
                check(
                    capabilities.is_subset(&plugin.capabilities),
                    GatewayError::Invalid(
                        "an extension can only be granted what its manifest requests",
                    ),
                )?;
                plugin.granted = capabilities;
                store.persist(Some(EventKind::ExtensionChanged { id: extension }))?;
                drop(store);
                // Running extension calls and approval waits re-check that
                // their tool is still offered.
                self.policy_changed();
                Ok(Reply::Ok)
            }
            Command::EnableExtension { extension, enabled } => {
                let mut store = self.lock()?;
                store
                    .state
                    .plugins
                    .iter_mut()
                    .find(|p| p.id == extension)
                    .ok_or(GatewayError::NotFound("extension not found"))?
                    .enabled = enabled;
                store.persist(Some(EventKind::ExtensionChanged { id: extension }))?;
                drop(store);
                // Running extension calls and approval waits re-check that
                // their tool is still offered.
                self.policy_changed();
                Ok(Reply::Ok)
            }
            Command::InstallExtension { manifest, module } => {
                let summary = self.extensions.install(manifest, module).await?;
                self.policy_changed();
                Ok(Reply::Extension(Box::new(summary)))
            }
            Command::UninstallExtension { extension } => {
                self.extensions.uninstall(extension).await?;
                // Running calls and approval waits re-check their tool.
                self.policy_changed();
                Ok(Reply::Ok)
            }
            Command::ScheduleJob {
                name,
                thread,
                text,
                schedule,
                kind,
            } => self
                .schedule_job(name, thread, text, kind, schedule, JobAuthor::User)
                .map(|job| Reply::Job(Box::new(job))),
            Command::SetJobEnabled { id, enabled } => self.set_job_enabled(id, enabled),
            Command::RemoveJob { id } => self.remove_job(id),
            Command::RunJob { id } => self.run_job(id),
            Command::JobRuns { id } => self.job_runs(id),
            Command::SetJobDelivery { id, to } => self.set_job_delivery(id, to),
            Command::Steer { thread, text } => self.steer(thread, text),
            Command::PauseRun { thread } => self.set_paused(thread, true),
            Command::ResumeRun { thread } => self.set_paused(thread, false),
            Command::InstallProposal { digest } => {
                let summary = self.extensions.install_proposal(digest).await?;
                self.policy_changed();
                Ok(Reply::Extension(Box::new(summary)))
            }
            Command::DismissProposal { digest } => {
                self.extensions.dismiss_proposal(digest).await?;
                Ok(Reply::Ok)
            }
            Command::Skills => Ok(Reply::Skills(self.skills()?)),
            Command::AgentProfiles => Ok(Reply::AgentProfiles(self.agent_profiles().await?)),
            Command::AgentTeams => Ok(Reply::AgentTeams(self.agent_teams().await?)),
            Command::Agents => Ok(Reply::Agents(self.agents().await?)),
            Command::Tickets { query } => Ok(Reply::Tickets(self.tickets(query)?)),
            Command::Ticket { id } => Ok(Reply::Ticket(Box::new(self.ticket_view(id)?))),
            Command::TicketHistory { id, before, limit } => Ok(Reply::TicketHistory(
                self.ticket_history(id, before, limit)?,
            )),
            Command::TicketTrail { id } => Ok(Reply::TicketTrail(self.ticket_trail(id)?)),
            Command::AgentQueue { agent } => {
                Ok(Reply::AgentQueue(Box::new(self.agent_queue(agent)?)))
            }
            Command::OpenTicket { draft } => {
                let view = self.open_ticket(draft)?;
                self.tickets_changed();
                Ok(Reply::Ticket(Box::new(view)))
            }
            Command::ChangeTicket {
                id,
                expected_revision,
                change,
            } => {
                let view = self.change_ticket(id, expected_revision, change).await?;
                Ok(Reply::Ticket(Box::new(view)))
            }
            Command::Triggers { project, after } => {
                Ok(Reply::Triggers(self.list_triggers(project, after)?))
            }
            Command::AddTrigger { draft } => Ok(Reply::Trigger(Box::new(
                self.add_trigger(draft, a206_core::triggers::TriggerAuthor::User)?,
            ))),
            Command::EditTrigger {
                id,
                expected_revision,
                draft,
            } => Ok(Reply::Trigger(Box::new(self.edit_trigger(
                id,
                expected_revision,
                draft,
            )?))),
            Command::SetTriggerEnabled { id, enabled } => Ok(Reply::Trigger(Box::new(
                self.set_trigger_enabled(id, enabled)?,
            ))),
            Command::FireTrigger { id } => Ok(Reply::Trigger(Box::new(self.fire_trigger_now(id)?))),
            Command::RemoveTrigger { id } => {
                self.remove_trigger(id)?;
                Ok(Reply::Ok)
            }
            Command::TriggerFirings { id } => Ok(Reply::TriggerFirings(self.trigger_firings(id)?)),
            Command::Graphs { owner } => Ok(Reply::Graphs(self.graph_summaries(owner.as_ref())?)),
            Command::Graph { owner, name } => {
                Ok(Reply::Graph(Box::new(self.graph_for_user(&owner, &name)?)))
            }
            Command::SaveGraph { owner, draft } => {
                let graph = self.save_graph_as_user(owner, draft, None)?;
                Ok(Reply::Graph(Box::new(
                    self.graph_for_user(&graph.owner, &graph.draft.name)?,
                )))
            }
            Command::SaveGraphOver {
                owner,
                draft,
                replaces,
            } => {
                let graph = self.save_graph_as_user(owner, draft, Some(replaces))?;
                Ok(Reply::Graph(Box::new(
                    self.graph_for_user(&graph.owner, &graph.draft.name)?,
                )))
            }
            Command::SetGraphEnabled {
                owner,
                name,
                enabled,
            } => {
                self.set_graph_enabled(&owner, &name, enabled)?;
                Ok(Reply::Graph(Box::new(self.graph_for_user(&owner, &name)?)))
            }
            Command::DeleteGraph { owner, name } => {
                self.delete_graph(&owner, &name)?;
                Ok(Reply::Ok)
            }
            Command::Peers => Ok(Reply::Peers(self.list_peers()?)),
            Command::PairPeer {
                name,
                key,
                fingerprint,
            } => Ok(Reply::Peer(Box::new(self.pair_peer(
                &name,
                &key,
                &fingerprint,
            )?))),
            Command::UnpairPeer { name } => {
                self.unpair_peer(&name)?;
                Ok(Reply::Ok)
            }
            Command::UpdateThreadAnnotations {
                thread,
                title,
                archived,
                starred,
                tags,
                group_id,
            } => self.update_thread_annotations(thread, title, archived, starred, tags, group_id),
            Command::DeleteThread { thread } => self.delete_thread(thread),
            Command::ListThreads {
                cursor,
                limit,
                filter,
            } => self.list_threads(cursor, limit, filter),
            Command::ForkThread {
                source,
                up_to_message,
                title,
                mode,
                cwd,
            } => self.fork_thread(source, up_to_message, title, mode, cwd),
            Command::Subscribe { since } => match self.subscribe(since)? {
                SubscribeOutcome::Subscribed {
                    last_event, replay, ..
                } => Ok(Reply::Subscribed {
                    subscription: Id::new_v4(),
                    last_event,
                    replay,
                }),
                SubscribeOutcome::ResyncRequired {
                    last_event,
                    earliest_available,
                } => Ok(Reply::ResyncRequired {
                    last_event,
                    earliest_available,
                }),
            },
            Command::Unsubscribe { .. } => Ok(Reply::Ok),
            Command::Watchers => Ok(Reply::Watchers(self.list_watchers()?)),
            Command::AddWatcher { draft } => Ok(Reply::Watcher(Box::new(self.add_watcher(draft)?))),
            Command::RemoveWatcher { id } => {
                self.remove_watcher(id)?;
                Ok(Reply::Ok)
            }
            Command::Agent { id } => Ok(Reply::Agent(Box::new(self.agent(id).await?))),
            Command::SaveAgent {
                draft,
                expected_digest,
            } => {
                let checked = match expected_digest {
                    None => self.check_reused_agent_id(&draft.id).await?,
                    Some(_) => None,
                };
                if self.disables_agent(&draft)? {
                    // A save refused for its own reasons must not leave the
                    // credentials disabled: check it first.
                    self.check_save(&draft, expected_digest.as_deref())?;
                    self.disable_owned_credentials(&draft.id, false).await?;
                }
                self.save_agent(draft, expected_digest, checked)?;
                self.tickets_changed();
                Ok(Reply::Ok)
            }
            Command::DeleteAgent {
                id,
                expected_digest,
            } => {
                // A delete refused for its own reasons must not leave the
                // credentials disabled and the user's: check it first.
                self.check_delete(&id, &expected_digest)?;
                self.disable_owned_credentials(&id, true).await?;
                self.delete_agent(id, expected_digest)?;
                self.tickets_changed();
                Ok(Reply::Ok)
            }
            Command::StartAgentConversation {
                project,
                agent,
                title,
            } => self.start_agent_conversation(project, agent, title),
            Command::MigrationPlan => Ok(Reply::Migration(Box::new(self.migration_plan()?))),
            Command::ApplyMigration { digest } => {
                let plan = self.apply_migration(&digest)?;
                self.tickets_changed();
                Ok(Reply::Migration(Box::new(plan)))
            }
            Command::ConfirmMigration { digest } => {
                Ok(Reply::Migration(Box::new(self.confirm_migration(&digest)?)))
            }
            Command::PersonalityProposal { project } => Ok(Reply::PersonalityProposal(Box::new(
                self.personality_proposal(project).await?,
            ))),
            Command::SetStaffing { staffing, expected } => {
                let reply = self.set_staffing(staffing, expected)?;
                self.tickets_changed();
                Ok(reply)
            }
            Command::RemoveStaffing { expected } => {
                let reply = self.remove_staffing(expected)?;
                self.tickets_changed();
                Ok(reply)
            }
            Command::SaveAgentProfile {
                draft,
                expected_digest,
            } => {
                self.save_agent_profile(draft, expected_digest).await?;
                Ok(Reply::Ok)
            }
            Command::SaveAgentTeam {
                draft,
                expected_digest,
            } => {
                self.save_agent_team(draft, expected_digest).await?;
                Ok(Reply::Ok)
            }
            Command::ReadSkill { name } => Ok(Reply::Skill(self.read_skill(&name)?)),
            Command::SetSkillEnabled {
                name,
                enabled,
                digest,
            } => {
                self.set_skill_enabled(&name, enabled, digest.as_deref())?;
                Ok(Reply::Ok)
            }
            Command::ProjectSkills { project } => {
                Ok(Reply::Skills(self.project_skills(project).await?))
            }
            Command::ReadProjectSkill { project, name } => {
                Ok(Reply::Skill(self.read_project_skill(project, &name).await?))
            }
            Command::SetProjectSkillEnabled {
                project,
                name,
                enabled,
                digest,
            } => {
                self.set_project_skill_enabled(project, &name, enabled, digest.as_deref())
                    .await?;
                Ok(Reply::Ok)
            }
            Command::ConnectMcpServer { name } => {
                self.connect_mcp(&name).await?;
                Ok(Reply::Ok)
            }
            Command::DisconnectMcpServer { name } => {
                self.disconnect_mcp(&name)?;
                Ok(Reply::Ok)
            }
            Command::Drain => {
                let mut admission = self
                    .admission
                    .lock()
                    .map_err(poisoned("gateway admission"))?;
                check(
                    !admission.shutting_down,
                    GatewayError::Conflict("gateway shutdown is already in progress"),
                )?;
                admission.draining = true;
                Ok(Reply::Ok)
            }
            Command::CancelDrain => {
                let mut admission = self
                    .admission
                    .lock()
                    .map_err(poisoned("gateway admission"))?;
                check(
                    !admission.shutting_down,
                    GatewayError::Conflict("gateway shutdown is already in progress"),
                )?;
                admission.draining = false;
                drop(admission);
                // Wake the scheduler so any due jobs held back during drain run now.
                self.jobs_changed.notify_one();
                Ok(Reply::Ok)
            }
            Command::Shutdown => {
                // Serialize independent shutdown attempts so a failed one's
                // rollback cannot reopen admission during another one's cleanup.
                let mut committed = self.shutdown_committed.lock().await;
                if *committed {
                    return Ok(Reply::Ok);
                }
                let mut drain = DrainAttempt::begin(&self.admission)?;
                tokio::time::timeout(std::time::Duration::from_secs(15), async {
                    loop {
                        // Admission is closed. Repeat cancellation for requests
                        // admitted before stop that only now acquired their task token.
                        for token in self.running.lock().map_err(poisoned("run"))?.values() {
                            token.cancel();
                        }
                        for token in self
                            .downloads
                            .lock()
                            .map_err(poisoned("download"))?
                            .values()
                        {
                            token.cancel();
                        }
                        self.backend_logins
                            .lock()
                            .map_err(poisoned("backend logins"))?
                            .cancel_all();
                        let runs = self.running.lock().map_err(poisoned("run"))?.len();
                        let downloads = self.downloads.lock().map_err(poisoned("download"))?.len();
                        let active = self
                            .admission
                            .lock()
                            .map_err(poisoned("gateway admission"))?
                            .active;
                        if active == 0 && runs == 0 && downloads == 0 {
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                    }
                    self.torrents.shutdown().await;
                    self.joshua.lock().await.stop_all().await;
                    {
                        let mut store = self.lock()?;
                        store.state.reset_runtime_joshua();
                        store.persist(Some(EventKind::SettingsChanged))?;
                    }
                    self.mcp.stop_all()?;
                    Ok::<_, GatewayError>(())
                })
                .await
                .map_err(GatewayError::ShutdownTimeout)??;
                // Persist user intent before acknowledging stop. Ordinary
                // clients cannot resurrect a deliberately stopped service.
                crate::service::mark_stopped(&self.lock()?.root)
                    .map_err(GatewayError::MarkStopped)?;
                drain.committed = true;
                *committed = true;
                Ok(Reply::Ok)
            }
        }
    }
    /// The scope of a user acting directly: their grant to the extension,
    /// on the project they chose.
    fn user_scope(&self, project: Option<Id>) -> Result<crate::extension_host::Scope> {
        let (workspace, ceiling) = match project {
            Some(id) => {
                let store = self.lock()?;
                let root = project_root(&store, id)?;
                let ceiling = if trust::is_project_trusted(&store, id) {
                    None
                } else {
                    // Restricted Mode suppresses Execute even for direct
                    // extension calls targeting an untrusted workspace (AUTH-039).
                    Some(
                        [
                            Capability::ReadWorkspace,
                            Capability::WriteWorkspace,
                            Capability::Network,
                            Capability::Web,
                            Capability::GitRead,
                            Capability::GitWrite,
                            Capability::ReviewPullRequests,
                            Capability::Download,
                            Capability::Browser,
                            Capability::UseSecret,
                            Capability::ManageCredentials,
                            Capability::SpawnAgent,
                            Capability::ReadHarness,
                            Capability::ChangeSettings,
                        ]
                        .into_iter()
                        .collect(),
                    )
                };
                (Some(root), ceiling)
            }
            None => (None, None),
        };
        Ok(crate::extension_host::Scope {
            workspace,
            ceiling,
            current: None,
            project_skills: None,
            folders: None,
            use_for: None,
        })
    }
    /// The extension host the run engine calls tools through.
    pub fn extensions(&self) -> &crate::extension_host::ExtensionHost {
        &self.extensions
    }
    fn project_root(&self, id: Id) -> Result<PathBuf> {
        project_root(&*self.lock()?, id)
    }
    /// Where paths attached in conversation `thread` resolve, and what may
    /// not be attached.
    fn attach_rules(&self, thread: Id) -> Result<crate::attach::Rules> {
        let store = self.lock()?;
        let project = store.thread(thread)?.project;
        let mut hidden = a206_sandbox::hidden_home_paths();
        hidden.push(store.root.clone());
        Ok(crate::attach::Rules {
            project: project.map(|id| project_root(&store, id)).transpose()?,
            home: std::env::var_os("HOME").map(PathBuf::from),
            state_root: store.root.clone(),
            hidden,
        })
    }
    /// Read `paths` for a message to `thread`, text within `room` bytes;
    /// images are staged as `StageImage` stages them.
    async fn attach_paths(&self, thread: Id, paths: Vec<String>, room: usize) -> Result<Reply> {
        check(
            !paths.is_empty() && paths.len() <= crate::attach::MAX_PATHS,
            crate::attach::AttachError::TooMany,
        )?;
        let rules = self.attach_rules(thread)?;
        let (store, staged, images) =
            (self.store.clone(), self.staged.clone(), self.images.clone());
        tokio::task::spawn_blocking(move || -> Result<Reply> {
            let mut room = room.min(crate::attach::MAX_ROOM);
            let mut read = a206_core::AttachedPaths::default();
            for path in &paths {
                match crate::attach::read(&rules, path, room)? {
                    crate::attach::Attached::Text(attachment) => {
                        room -= attachment.text.len().min(room);
                        read.attachments.push(attachment);
                    }
                    crate::attach::Attached::Image { name, data } => {
                        check(
                            read.images.len() < MAX_IMAGES,
                            GatewayError::Invalid("attach at most four images"),
                        )?;
                        read.images
                            .push(stage_unsent(&store, &staged, &images, &name, &data)?);
                    }
                }
            }
            Ok(Reply::AttachedPaths(read))
        })
        .await?
    }
    async fn start_download(
        &self,
        url: String,
        name: String,
        sha256: Option<String>,
        models_directory: bool,
    ) -> Result<Reply> {
        let parsed = url::Url::parse(&url).map_err(GatewayError::DownloadUrl)?;
        check(
            parsed.scheme() == "https"
                && parsed.username().is_empty()
                && parsed.password().is_none(),
            GatewayError::Invalid("downloads require credential-free HTTPS URLs"),
        )?;
        check(
            !name.is_empty()
                && name.len() < 200
                && !name.starts_with('.')
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
            GatewayError::Invalid("use a simple filename without directories"),
        )?;
        if let Some(hash) = &sha256 {
            check(
                hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
                GatewayError::Invalid("SHA-256 must contain 64 hexadecimal characters"),
            )?;
        }
        let download = Download {
            id: Id::new_v4(),
            name: name.clone(),
            source: parsed.origin().ascii_serialization(),
            received: 0,
            total: None,
            state: DownloadState::Queued,
            error: None,
            sha256,
            failure: None,
            joshua_instance: None,
            group: None,
            resumable: true,
            transport: DownloadTransport::Http,
            peers: None,
        };
        let target = {
            let mut store = self.lock()?;
            let target = if models_directory {
                crate::joshua::models_directory()?
            } else {
                store.root.join("downloads")
            };
            std::fs::create_dir_all(&target).map_err(GatewayError::DownloadDirectory)?;
            check(
                !target.join(&download.name).exists(),
                GatewayError::Conflict("destination already exists"),
            )?;
            check(
                !store
                    .state
                    .downloads
                    .iter()
                    .any(|d| d.name == download.name && d.state.is_incomplete()),
                GatewayError::Conflict("filename already has an active or paused transfer"),
            )?;
            store.state.downloads.push(download.clone());
            store.persist(Some(EventKind::DownloadChanged(download.clone())))?;
            store.record_download_staging(
                download.id,
                &model_downloads::part_file_path(&target, &download.name, download.id),
            );
            target
        };
        self.download_resume
            .lock()
            .map_err(poisoned("download resume"))?
            .insert(
                download.id,
                model_downloads::DownloadResumeSpec::Http {
                    url: url.clone(),
                    target_dir: target.clone(),
                    file_name: name.clone(),
                    overwrite: false,
                    validator: None,
                    joshua: None,
                },
            );
        self.spawn_resumable_http_worker(download.clone(), url, target, name, false, None, None)?;
        Ok(Reply::Download(download))
    }
    fn update_download(&self, id: Id, update: impl FnOnce(&mut Download)) -> Result<Download> {
        let mut store = self.lock()?;
        let download = store
            .state
            .downloads
            .iter_mut()
            .find(|d| d.id == id)
            .ok_or(GatewayError::NotFound("download disappeared"))?;
        update(download);
        let copy = download.clone();
        store.persist(Some(EventKind::DownloadChanged(copy.clone())))?;
        Ok(copy)
    }
    #[cfg(test)]
    async fn transfer_response(
        &self,
        download: &Download,
        target: &Path,
        response: reqwest::Response,
    ) -> Result<()> {
        self.transfer_response_with(download, target, &download.name, false, None, response)
            .await
    }
    async fn transfer_response_with(
        &self,
        download: &Download,
        target: &Path,
        file_name: &str,
        overwrite: bool,
        recheck: Option<PublishRecheck<'_>>,
        response: reqwest::Response,
    ) -> Result<()> {
        let total = response.content_length();
        let updated = self.update_download(download.id, |d| {
            if d.state != DownloadState::Cancelled {
                d.state = DownloadState::Running;
                d.total = total;
            }
        })?;
        check(
            updated.state != DownloadState::Cancelled,
            GatewayError::DownloadCancelled,
        )?;
        // Create synchronously under an owning guard: cancellation must not race an
        // unfinished asynchronous open, leaving a file with no cleanup owner.
        let prefix_name = file_name.rsplit('/').next().unwrap_or(file_name);
        let partial = tempfile::Builder::new()
            .prefix(&format!("{prefix_name}.{}.", download.id))
            .suffix(".part")
            .tempfile_in(target)
            .map_err(GatewayError::Partial)?;
        let mut file = tokio::fs::File::from_std(partial.reopen().map_err(GatewayError::Partial)?);
        let mut stream = response.bytes_stream();
        let mut hasher = Sha256::new();
        let mut received = 0;
        let mut last_event = std::time::Instant::now();
        while let Some(bytes) = stream.next().await {
            let bytes = bytes.map_err(crate::network::transport)?;
            let cancelled = self
                .lock()?
                .state
                .downloads
                .iter()
                .any(|d| d.id == download.id && d.state == DownloadState::Cancelled);
            check(!cancelled, GatewayError::DownloadCancelled)?;
            file.write_all(&bytes)
                .await
                .map_err(GatewayError::Partial)?;
            hasher.update(&bytes);
            received += bytes.len() as u64;
            if last_event.elapsed() >= std::time::Duration::from_millis(250) {
                self.update_download(download.id, |d| d.received = received)?;
                last_event = std::time::Instant::now();
            }
        }
        file.sync_all().await.map_err(GatewayError::Partial)?;
        drop(file);
        let digest = format!("{:x}", hasher.finalize());
        check(
            download
                .sha256
                .as_ref()
                .is_none_or(|expected| expected.eq_ignore_ascii_case(&digest)),
            GatewayError::Integrity,
        )?;
        if let Some(expected) = total {
            check(
                expected == received,
                GatewayError::Length { expected, received },
            )?;
        }
        // Publication is serialized with cancellation and re-checked against live grants.
        let mut store = self.lock()?;
        if let Some(recheck) = recheck {
            recheck(&store)?;
        }
        let current = store
            .state
            .downloads
            .iter_mut()
            .find(|d| d.id == download.id)
            .ok_or(GatewayError::NotFound("download disappeared"))?;
        check(
            current.state != DownloadState::Cancelled,
            GatewayError::DownloadCancelled,
        )?;
        let destination = target.join(file_name);
        if overwrite {
            partial
                .persist(destination)
                .map_err(|error| GatewayError::Publish(error.error))?;
        } else {
            partial
                .persist_noclobber(destination)
                .map_err(|error| GatewayError::Publish(error.error))?;
        }
        current.received = received;
        current.sha256 = Some(digest);
        current.state = DownloadState::Complete;
        let event = current.clone();
        store.persist(Some(EventKind::DownloadChanged(event)))?;
        Ok(())
    }
}
pub fn scoped_path(root: &Path, path: &str) -> Result<PathBuf> {
    check(
        !Path::new(path).is_absolute(),
        GatewayError::Invalid("document path must be relative to the project"),
    )?;
    let root = root.canonicalize().map_err(GatewayError::Workspace)?;
    let target = root
        .join(path)
        .canonicalize()
        .map_err(GatewayError::Document)?;
    check(
        target.starts_with(&root),
        GatewayError::Denied("document escapes the project"),
    )?;
    Ok(target)
}
/// Whether an external runtime is given the program directories at launch:
/// its backend opted in and the thread may run programs.
fn holds_programs(backend: Option<&BackendConfig>, grant: &Grant) -> bool {
    backend.is_some_and(|b| b.program_directories)
        && grant.capabilities.contains(&Capability::Execute)
}
/// Replace `settings.toml` atomically with `settings`. A sealed store
/// keeps its settings only in its encrypted database (ENV-003).
fn write_settings(store: &Store, settings: &Settings) -> Result<()> {
    if store.sealer.is_some() {
        return Ok(());
    }
    let root = &store.root;
    let text = toml::to_string_pretty(settings).map_err(GatewayError::EncodeSettings)?;
    let temporary = root.join("settings.toml.new");
    std::fs::write(&temporary, text)
        .and_then(|()| std::fs::File::open(&temporary)?.sync_all())
        .and_then(|()| std::fs::rename(&temporary, root.join("settings.toml")))
        .map_err(GatewayError::WriteSettings)
}
/// Record when the run that `origin` started ended (RUN-083).
fn finish_turn(thread: &mut Thread, origin: Option<Id>) {
    thread.model_started = None;
    let timing = origin.and_then(|origin| {
        thread
            .messages
            .iter_mut()
            .find(|message| message.id == origin)
            .and_then(|message| message.timing.as_mut())
    });
    if let Some(timing) = timing
        && timing.finished.is_none()
    {
        timing.finished = Some(a206_core::now_millis());
    }
}
/// Mark a run Failed with its structured report, shown after any partial text.
fn fail_run(thread: &mut Thread, id: Id, error: &(dyn std::error::Error + 'static)) {
    let report = crate::error::correlated("run", id, error);
    let backend_path_failure = (thread.backend != CodingBackend::Native
        && std::iter::successors(Some(error), |cause| cause.source()).any(|cause| {
            cause
                .downcast_ref::<crate::backends::BackendError>()
                .or_else(|| match cause.downcast_ref::<GatewayError>() {
                    Some(GatewayError::Backend(backend)) => Some(backend),
                    _ => None,
                })
                .is_some_and(crate::backends::BackendError::is_backend_path_failure)
        }))
    .then(|| a206_core::BackendPathFailure {
        backend: thread.backend,
        acp_agent: thread.acp_agent.clone(),
    });
    thread.state = RunState::Failed;
    thread.messages.push(Message::new(
        Role::System,
        report.detail(),
        now(),
        thread.backend,
    ));
    thread.error = Some(report);
    thread.backend_path_failure = backend_path_failure;
}
/// The provider account and API-reported model metadata a thread's next
/// model request uses, after checking the model is still permitted.
fn native_model(snapshot: &Snapshot, thread: &Thread) -> Result<(ProviderConfig, ModelInfo)> {
    let key = thread.model.as_ref().ok_or(GatewayError::Invalid(
        "connect a provider and select a model first",
    ))?;
    validate_model(snapshot, key)?;
    let info = snapshot
        .catalogs
        .iter()
        .flat_map(|c| &c.models)
        .find(|m| &m.key == key)
        .cloned()
        .ok_or(GatewayError::Conflict("model metadata missing"))?;
    if let Some(parent) = thread.parent {
        let parent = snapshot
            .threads
            .iter()
            .find(|t| t.id == parent)
            .ok_or(GatewayError::NotFound("thread not found"))?;
        check(
            parent.subagent_models.contains(key),
            GatewayError::Denied("parent revoked this subagent model"),
        )?;
    }
    let config = snapshot
        .settings
        .providers
        .iter()
        .find(|p| p.id == key.provider)
        .cloned()
        .ok_or(GatewayError::NotFound("provider not configured"))?;
    Ok((config, info))
}
/// Whether `key` is listed only by catalogs that have expired: a refresh
/// lists it again.
fn listing_expired(snapshot: &Snapshot, key: &ModelKey) -> bool {
    let listed = |c: &&a206_core::Catalog| c.models.iter().any(|m| &m.key == key);
    let mut catalogs = snapshot.catalogs.iter().filter(listed).peekable();
    catalogs.peek().is_some() && catalogs.all(|c| c.stale(now()))
}
/// Refuse a mode only an agent's conversation runs in (Operate, Manage)
/// for a conversation the user or a delegating conversation configures.
pub(super) fn not_agent_only(mode: Mode) -> Result<()> {
    check(
        !mode.agent_only(),
        GatewayError::Invalid(
            "Operate and Manage are agent functions: start a conversation with an agent of that function",
        ),
    )
}

/// Refuse changing a staffed agent's or agent-backed helper's fixed mode, or
/// setting an agent-only mode on a conversation that does not already have it
/// (RUN-050).
pub(super) fn check_mode_change(thread: &Thread, mode: Mode) -> Result<()> {
    if thread.mode != mode {
        staffing::check_not_staffed(thread)?;
        not_agent_only(mode)?;
        check(
            thread.works_as.is_none(),
            GatewayError::Denied(
                "a helper keeps the mode of the agent it works as; start another helper to work as another agent",
            ),
        )?;
    }
    Ok(())
}

/// Refuses a model no live catalog lists: with
/// [`GatewayError::CatalogExpired`] when only expired catalogs list it, so a
/// caller can tell a listing a refresh restores from a model that is gone.
fn validate_model(snapshot: &Snapshot, key: &ModelKey) -> Result<()> {
    check(
        !listing_expired(snapshot, key),
        GatewayError::CatalogExpired,
    )?;
    check(
        snapshot
            .catalogs
            .iter()
            .any(|c| !c.stale(now()) && c.models.iter().any(|m| &m.key == key)),
        GatewayError::Conflict(
            "model is unavailable or its API catalog has expired; refresh the provider",
        ),
    )?;
    Ok(())
}
/// Maximum concurrent requests dispatched on one gateway byte-stream connection.
pub const CONNECTION_CONCURRENCY: usize = 16;

pub async fn serve_connection<R, W>(gateway: Gateway, mut input: R, mut output: W) -> Result<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    const MAX_CONN_SUBSCRIPTIONS: usize = 16;
    let (sender, mut receiver) =
        tokio::sync::mpsc::channel::<(Response<Reply>, StopAfterReply)>(64);
    let writer = tokio::spawn(async move {
        while let Some((reply, stop)) = receiver.recv().await {
            let delivered = transport::write_frame(&mut output, &reply).await;
            // Cleanup and current stop intent are already committed. A lost
            // acknowledgement must not leave a live gateway stuck draining.
            drop(stop);
            delivered?;
        }
        Ok::<(), transport::FrameError>(())
    });
    let semaphore = Arc::new(tokio::sync::Semaphore::new(CONNECTION_CONCURRENCY));
    let mut tasks = tokio::task::JoinSet::new();
    let stop = gateway.stop_signal();
    let conn_cancel = tokio_util::sync::CancellationToken::new();
    let subscriptions: Arc<Mutex<BTreeMap<Id, (u64, tokio_util::sync::CancellationToken)>>> =
        Arc::default();
    let mut next_sub_gen: u64 = 0;
    #[derive(serde::Deserialize)]
    struct RequestEnvelope {
        id: Id,
        #[serde(rename = "body")]
        _body: serde::de::IgnoredAny,
    }
    loop {
        let payload = tokio::select! {
            _ = stop.cancelled() => break,
            frame = transport::read_raw_frame(&mut input) => frame?,
        };
        let Some(payload) = payload else { break };
        let request = match a206_protocol::decode_payload::<Request<Command>>(&payload) {
            Ok(request) => request,
            Err(a206_protocol::Error::Decode(error)) => {
                // When the outer Request envelope is valid MessagePack with an
                // `id` and `body`, the peer sent a command variant this gateway
                // build does not implement. Reply with a structured Protocol
                // error instead of dropping the socket so callers get an
                // actionable message and remaining work on the connection stays
                // intact.
                if let Ok(envelope) = a206_protocol::decode_payload::<RequestEnvelope>(&payload) {
                    tracing::warn!(
                        request_id = %envelope.id,
                        error = &error as &dyn std::error::Error,
                        "client sent an unsupported gateway command"
                    );
                    let report = ErrorReport::new(
                        ErrorKind::Protocol,
                        "the running gateway is an older build and does not support this command; restart the gateway",
                    )
                    .with_correlation(envelope.id);
                    sender
                        .send((
                            Response {
                                id: envelope.id,
                                body: Reply::Error(report),
                            },
                            StopAfterReply(None),
                        ))
                        .await
                        .map_err(|_| GatewayError::ReplyChannel)?;
                    continue;
                }
                return Err(
                    transport::FrameError::Protocol(a206_protocol::Error::Decode(error)).into(),
                );
            }
            Err(error) => return Err(transport::FrameError::Protocol(error).into()),
        };
        match request.body {
            Command::Subscribe { since } => {
                let sub_id = request.id;
                let sub_cancel = conn_cancel.child_token();
                next_sub_gen = next_sub_gen.wrapping_add(1);
                let sub_gen = next_sub_gen;
                let reject = {
                    let mut active = subscriptions
                        .lock()
                        .map_err(poisoned("connection subscriptions"))?;
                    if active.contains_key(&sub_id) {
                        Some(GatewayError::Conflict(
                            "subscription id is already active on this connection",
                        ))
                    } else if active.len() >= MAX_CONN_SUBSCRIPTIONS {
                        Some(GatewayError::Conflict(
                            "too many active subscriptions on this connection",
                        ))
                    } else {
                        active.insert(sub_id, (sub_gen, sub_cancel.clone()));
                        None
                    }
                };
                if let Some(error) = reject {
                    let body = Reply::Error(crate::error::correlated("subscribe", sub_id, &error));
                    sender
                        .send((Response { id: sub_id, body }, StopAfterReply(None)))
                        .await
                        .map_err(|_| GatewayError::ReplyChannel)?;
                } else {
                    let gateway = gateway.clone();
                    let sender = sender.clone();
                    let subscriptions = subscriptions.clone();
                    let stop_signal = stop.clone();
                    tasks.spawn(async move {
                        let outcome = gateway.subscribe(since);
                        let result = match outcome {
                            Err(error) => {
                                let body = Reply::Error(crate::error::correlated(
                                    "subscribe",
                                    sub_id,
                                    &error,
                                ));
                                sender
                                    .send((Response { id: sub_id, body }, StopAfterReply(None)))
                                    .await
                                    .map_err(|_| GatewayError::ReplyChannel)
                            }
                            Ok(SubscribeOutcome::ResyncRequired {
                                last_event,
                                earliest_available,
                            }) => sender
                                .send((
                                    Response {
                                        id: sub_id,
                                        body: Reply::ResyncRequired {
                                            last_event,
                                            earliest_available,
                                        },
                                    },
                                    StopAfterReply(None),
                                ))
                                .await
                                .map_err(|_| GatewayError::ReplyChannel),
                            Ok(SubscribeOutcome::Subscribed {
                                last_event,
                                replay,
                                mut live,
                            }) => {
                                let ack = Response {
                                    id: sub_id,
                                    body: Reply::Subscribed {
                                        subscription: sub_id,
                                        last_event,
                                        replay,
                                    },
                                };
                                let fits_frame = a206_protocol::encoded_size(&ack).is_ok_and(
                                    |size| size <= a206_protocol::HEADER + a206_protocol::MAX_FRAME,
                                );
                                if !fits_frame {
                                    sender
                                        .send((
                                            Response {
                                                id: sub_id,
                                                body: Reply::ResyncRequired {
                                                    last_event,
                                                    earliest_available: last_event,
                                                },
                                            },
                                            StopAfterReply(None),
                                        ))
                                        .await
                                        .map_err(|_| GatewayError::ReplyChannel)
                                } else {
                                    if sender.send((ack, StopAfterReply(None))).await.is_ok() {
                                        loop {
                                            let pushed = tokio::select! {
                                                _ = sub_cancel.cancelled() => break,
                                                _ = stop_signal.cancelled() => break,
                                                item = live.recv() => item,
                                            };
                                            match pushed {
                                                Ok(event) => {
                                                    if sender
                                                        .send((
                                                            Response {
                                                                id: sub_id,
                                                                body: Reply::EventPush(event),
                                                            },
                                                            StopAfterReply(None),
                                                        ))
                                                        .await
                                                        .is_err()
                                                    {
                                                        break;
                                                    }
                                                }
                                                Err(
                                                    tokio::sync::broadcast::error::RecvError::Lagged(
                                                        _,
                                                    ),
                                                ) => {
                                                    let last_event = gateway.last_event_sequence();
                                                    // Writer closing ends the connection anyway.
                                                    sender
                                                        .send((
                                                            Response {
                                                                id: sub_id,
                                                                body: Reply::SubscriptionResync {
                                                                    last_event,
                                                                },
                                                            },
                                                            StopAfterReply(None),
                                                        ))
                                                        .await
                                                        .ignore();
                                                    break;
                                                }
                                                Err(
                                                    tokio::sync::broadcast::error::RecvError::Closed,
                                                ) => break,
                                            }
                                        }
                                    }
                                    Ok(())
                                }
                            }
                        };
                        if let Ok(mut active) = subscriptions.lock()
                            && active
                                .get(&sub_id)
                                .is_some_and(|(generation, _)| *generation == sub_gen)
                        {
                            active.remove(&sub_id);
                        }
                        result
                    });
                }
            }
            Command::Unsubscribe { subscription } => {
                if let Ok(mut active) = subscriptions.lock()
                    && let Some((_, token)) = active.remove(&subscription)
                {
                    token.cancel();
                }
                sender
                    .send((
                        Response {
                            id: request.id,
                            body: Reply::Ok,
                        },
                        StopAfterReply(None),
                    ))
                    .await
                    .map_err(|_| GatewayError::ReplyChannel)?;
            }
            _ => {
                let permit = semaphore
                    .clone()
                    .acquire_owned()
                    .await
                    .map_err(GatewayError::Limiter)?;
                let gateway = gateway.clone();
                let sender = sender.clone();
                tasks.spawn(async move {
                    let _permit = permit;
                    let (reply, stop) = gateway.request_with_effect(request).await;
                    let stop = StopAfterReply(stop.then(|| gateway.stop_signal()));
                    sender
                        .send((reply, stop))
                        .await
                        .map_err(|_| GatewayError::ReplyChannel)
                });
            }
        }
        while let Some(result) = tasks.try_join_next() {
            result??;
        }
    }
    conn_cancel.cancel();
    while let Some(result) = tasks.join_next().await {
        result??;
    }
    drop(sender);
    writer.await??;
    Ok(())
}

fn validate_acp_cwd(cwd: Option<String>) -> Result<Option<String>> {
    let Some(cwd) = cwd else {
        return Ok(None);
    };
    check(
        !cwd.trim().is_empty() && cwd.len() <= 4096 && !cwd.chars().any(char::is_control),
        GatewayError::Invalid("working directory metadata must be 1–4096 printable bytes"),
    )?;
    Ok(Some(cwd))
}

/// `effort` when the listing of `model` in `catalogs` offers it, for a conversation that
/// starts on `model` with a default its agent names (RUN-094). An effort the
/// model does not offer is left out rather than refused: the provider's own
/// default applies, as it would for an agent that names none.
fn offered_effort(catalogs: &[Catalog], model: &ModelKey, effort: Option<&str>) -> Option<String> {
    let effort = effort?;
    catalogs
        .iter()
        .flat_map(|c| &c.models)
        .find(|m| &m.key == model)
        .and_then(|m| m.reasoning_efforts.iter().find(|e| *e == effort))
        .cloned()
}

fn validate_effort(
    snapshot: &Snapshot,
    model: Option<&ModelKey>,
    effort: Option<&str>,
) -> Result<()> {
    if let Some(effort) = effort {
        let supported = model.and_then(|key| {
            snapshot
                .catalogs
                .iter()
                .flat_map(|c| &c.models)
                .find(|m| &m.key == key)
        });
        check(
            supported.is_some_and(|m| m.reasoning_efforts.iter().any(|v| v == effort)),
            GatewayError::Invalid("effort is not advertised by the selected model API"),
        )?;
    }
    Ok(())
}

/// The root directory of project `id`.
fn project_root(store: &Store, id: Id) -> Result<PathBuf> {
    Ok(store
        .state
        .projects
        .iter()
        .find(|p| p.id == id)
        .ok_or(GatewayError::NotFound("project not found"))?
        .root
        .clone()
        .into())
}

/// The build a Joshua instance launches; see [`crate::joshua::launch_build`].
fn joshua_launch_build(instance: &JoshuaInstanceState) -> Option<Vec<a206_core::JoshuaBackend>> {
    // An embedded instance runs the joshua crate already compiled into this
    // gateway; there is no installed build to choose.
    if instance.config.embedded {
        return None;
    }
    let preferred = instance.config.build_backends.clone().or_else(|| {
        instance
            .host_backends
            .as_ref()
            .map(a206_core::JoshuaHostBackends::recommended)
    });
    crate::joshua::launch_build(
        &instance.config.host,
        instance.installed_backends.as_deref(),
        preferred,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fork whose copy fits the snapshot limit but leaves less than the
    /// shortest prompt needs is refused, leaving existing conversations able
    /// to pass prompt admission.
    #[tokio::test]
    async fn a_fork_that_would_block_every_prompt_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(directory.path()).unwrap();
        // Shortest admissible prompt (`"x"`) needs 1 + MESSAGE_OVERHEAD + NEXT_ROUND.
        let needed = 1 + MESSAGE_OVERHEAD + run::NEXT_ROUND;
        let source = Thread::new(Id::new_v4().to_string(), Mode::Chat);
        let id = source.id;
        let (before, threads) = {
            let mut store = gateway.lock().unwrap();
            store.state.threads.push(source);
            let message = Message::new(Role::User, String::new(), 0, CodingBackend::Native);
            store.thread_mut(id).unwrap().messages.push(message);
            // A transcript that leaves room for a prompt now but, copied
            // once, would leave less than half the reserve.
            let empty = store.remaining().unwrap();
            let text = (empty - needed / 2) / 2;
            store.thread_mut(id).unwrap().messages[0].text = "x".repeat(text);
            assert!(store.remaining().unwrap() >= needed, "admits a prompt now");
            (store.remaining().unwrap(), store.state.threads.len())
        };
        let fork = |title: &str| Command::ForkThread {
            source: id,
            up_to_message: None,
            title: Some(title.into()),
            mode: None,
            cwd: None,
        };
        let refused = gateway.handle(fork("copy")).await.unwrap_err();
        assert!(matches!(refused, GatewayError::HistoryFull), "{refused:?}");
        {
            let store = gateway.lock().unwrap();
            assert_eq!(store.state.threads.len(), threads, "no thread was kept");
            assert_eq!(store.remaining().unwrap(), before, "nothing was stored");
        }
        // Existing conversation still passes the HistoryFull admission check.
        let send_err = gateway
            .handle(Command::Send {
                thread: id,
                text: "x".into(),
                attachments: Vec::new(),
                images: Vec::new(),
            })
            .await;
        assert!(
            !matches!(send_err, Err(GatewayError::HistoryFull)),
            "existing conversation must still pass prompt admission: {send_err:?}"
        );

        // Exact 1-byte boundary: if the fork leaves `MESSAGE_OVERHEAD + NEXT_ROUND`
        // (1 byte short of admitting `"x"`), it must still be rejected as HistoryFull.
        let boundary = {
            let mut store = gateway.lock().unwrap();
            let probe_title = "boundary".to_owned();
            let mut probe = Thread::new(probe_title.clone(), Mode::Chat);
            probe.messages = store.thread(id).unwrap().messages.clone();
            probe.forked_from = Some((id, None));
            let base_left = {
                store.state.threads.push(probe);
                let left = store.remaining().unwrap();
                store.state.threads.pop();
                left
            };
            // Each byte removed from source text frees ~2 bytes (source + fork).
            let target = MESSAGE_OVERHEAD + run::NEXT_ROUND;
            assert!(target < needed);
            if base_left < target {
                let shrink = (target - base_left) / 2;
                let cur = store.thread(id).unwrap().messages[0].text.len();
                store.thread_mut(id).unwrap().messages[0].text = "x".repeat(cur - shrink);
            } else {
                let grow = (base_left - target) / 2;
                let cur = store.thread(id).unwrap().messages[0].text.len();
                store.thread_mut(id).unwrap().messages[0].text = "x".repeat(cur + grow);
            }
            // Fine-tune by 1 byte at a time to hit `target` (or `target - 1`).
            loop {
                let mut probe = Thread::new(probe_title.clone(), Mode::Chat);
                probe.messages = store.thread(id).unwrap().messages.clone();
                probe.forked_from = Some((id, None));
                store.state.threads.push(probe);
                let post = store.remaining().unwrap();
                store.state.threads.pop();
                if post == target || post + 1 == target {
                    break post;
                }
                let cur = store.thread(id).unwrap().messages[0].text.len();
                if post > target {
                    store.thread_mut(id).unwrap().messages[0].text.push('x');
                } else {
                    store.thread_mut(id).unwrap().messages[0]
                        .text
                        .truncate(cur - 1);
                }
            }
        };
        assert!(boundary < needed);
        let refused_boundary = gateway.handle(fork("boundary")).await.unwrap_err();
        assert!(
            matches!(refused_boundary, GatewayError::HistoryFull),
            "expected HistoryFull at post-fork remaining={boundary}, needed={needed}: {refused_boundary:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_model_folder_must_be_a_plain_directory() {
        let dir = tempfile::tempdir().unwrap();
        let models = dir.path().join("models");
        let made = model_folder(&models, "ns--name").unwrap();
        assert!(made.is_dir());
        assert_eq!(model_folder(&models, "ns--name").unwrap(), made, "reused");
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, models.join("planted")).unwrap();
        assert!(matches!(
            model_folder(&models, "planted"),
            Err(GatewayError::Invalid(_))
        ));
    }

    #[test]
    fn a_helper_is_told_the_agent_it_works_as() {
        let mut thread = Thread::new(Id::new_v4().to_string(), Mode::Code);
        let role = Id::new_v4().to_string();
        thread.works_as = Some(Box::new(a206_core::agents::ThreadAgent {
            id: "rae".into(),
            name: "Rae".into(),
            digest: String::new(),
            role: role.clone(),
            personality: None,
            instructions: String::new(),
            skills: vec![],
            deleted: false,
        }));
        let prompt = with_profile("base".into(), &thread);
        assert!(prompt.starts_with("base\n\n## You are Rae"), "{prompt}");
        assert!(prompt.contains(&role), "{prompt}");
    }

    #[test]
    fn an_agents_free_text_is_hashed_before_command_journaling() {
        let private = |what: &str| format!("private agent {what}");
        let agent = Command::SaveAgent {
            draft: a206_core::AgentDraft {
                id: "books".into(),
                name: "Bookkeeper".into(),
                role: private("role"),
                personality: Some(private("personality")),
                function: a206_core::Function::Operate,
                instructions: private("instructions"),
                model: None,
                helper_models: vec![],
                capabilities: None,
                everywhere: Default::default(),
                tool_permissions: Default::default(),
                routes: vec![],
                reviewers: vec![],
                skills: vec![],
                max_active: 1,
                effort: None,
                accepts_from: vec![],
                avatar: None,
                disabled: false,
            },
            expected_digest: None,
        };
        let form = journal_form(&agent);
        let Command::SaveAgent { draft, .. } = form.as_ref() else {
            panic!("agent journal form expected");
        };
        let hashed =
            |what: &str| crate::instructions::hex(&Sha256::digest(private(what).as_bytes()));
        assert_eq!(draft.role, hashed("role"));
        assert_eq!(draft.personality, Some(hashed("personality")));
        assert_eq!(draft.instructions, hashed("instructions"));
        assert_eq!(draft.name, "Bookkeeper");
    }

    #[test]
    fn profile_and_team_instructions_are_hashed_before_command_journaling() {
        let private_text = "private profile instructions";
        let profile = Command::SaveAgentProfile {
            draft: a206_core::AgentProfileDraft {
                id: "reviewer".into(),
                name: "Reviewer".into(),
                description: None,
                mode: Some(Mode::Review),
                model: None,
                connection: None,
                capabilities: None,
                instructions: private_text.into(),
            },
            expected_digest: None,
        };
        let profile_form = journal_form(&profile);
        let Command::SaveAgentProfile { draft, .. } = profile_form.as_ref() else {
            panic!("profile journal form expected");
        };
        assert_ne!(draft.instructions, private_text);
        assert_eq!(
            draft.instructions,
            crate::instructions::hex(&Sha256::digest(private_text.as_bytes()))
        );

        let team = Command::SaveAgentTeam {
            draft: a206_core::AgentTeamDraft {
                id: "research".into(),
                name: "Research".into(),
                description: None,
                coordinator: "lead".into(),
                members: vec!["reader".into()],
                instructions: private_text.into(),
            },
            expected_digest: None,
        };
        let team_form = journal_form(&team);
        let Command::SaveAgentTeam { draft, .. } = team_form.as_ref() else {
            panic!("team journal form expected");
        };
        assert_ne!(draft.instructions, private_text);
        assert_eq!(
            draft.instructions,
            crate::instructions::hex(&Sha256::digest(private_text.as_bytes()))
        );
    }

    #[test]
    fn shortened_reasoning_is_marked_while_streaming_before_any_final_reply() {
        let mut thread = Thread::new(Id::new_v4().to_string(), Mode::Chat);
        let mut partial = PartialReply::default();
        let kept = Id::new_v4().to_string();
        partial.update(crate::backends::Progress::Reasoning {
            text: kept.clone(),
            shortened: false,
        });
        partial.apply(&mut thread);
        assert!(!thread.messages[0].reasoning_shortened);
        // The cut can arrive with nothing left to keep.
        partial.update(crate::backends::Progress::Reasoning {
            text: String::new(),
            shortened: true,
        });
        partial.apply(&mut thread);
        // A stream that fails here never reaches `finish`; the notice stays.
        let [message] = &thread.messages[..] else {
            panic!("one partial reply expected");
        };
        assert_eq!(message.reasoning, kept);
        assert!(message.reasoning_shortened);
    }

    /// ENV-004: a sealed gateway refuses commands that would write files it
    /// cannot seal yet, and serves the rest.
    #[tokio::test]
    async fn a_sealed_gateway_refuses_unsealed_writes() {
        let directory = tempfile::tempdir().unwrap();
        let key = crate::store::StoreKey::new(format!(
            "{}{}",
            Id::new_v4().simple(),
            Id::new_v4().simple()
        ))
        .unwrap();
        let gateway = Gateway::open_sealed(directory.path(), &key).unwrap();
        let reply = gateway
            .request(Request {
                id: Id::new_v4(),
                body: Command::StartJoshua {
                    label: Id::new_v4().to_string(),
                    model_file: Id::new_v4().to_string(),
                    port: 1,
                    remote: None,
                },
            })
            .await;
        let Reply::Error(report) = reply.body else {
            panic!("a sealed gateway ran a command that writes unsealed files");
        };
        assert_eq!(report.kind, ErrorKind::Unavailable);
        assert!(report.message.contains("sealed environment"));
        // A coding backend keeps files of its own; Agent 206 itself does not,
        // and choosing it with other tools is how those are changed.
        let choosing = |backend| Command::SetBackend {
            thread: Id::new_v4(),
            backend,
            capabilities: BTreeSet::new(),
        };
        for backend in CodingBackend::ALL {
            let refused = unsealed_writes(&choosing(backend)).is_some();
            assert_eq!(refused, backend != CodingBackend::Native, "{backend:?}");
        }
        let reply = gateway
            .request(Request {
                id: Id::new_v4(),
                body: Command::Snapshot,
            })
            .await;
        let Reply::Snapshot(snapshot) = reply.body else {
            panic!("a sealed gateway refused a snapshot");
        };
        // Its settings stay in the sealed database, never in settings.toml.
        let mut settings = snapshot.settings;
        let marker = Id::new_v4().to_string();
        settings.prompts[0].prompt = marker.clone();
        let reply = gateway
            .request(Request {
                id: Id::new_v4(),
                body: Command::SaveSettings(Box::new(settings)),
            })
            .await;
        assert!(matches!(reply.body, Reply::Ok), "{:?}", reply.body);
        assert!(!directory.path().join("settings.toml").exists());
        assert_eq!(
            gateway.snapshot().unwrap().settings.prompts[0].prompt,
            marker
        );
        // An ordinary gateway does not refuse it for being sealed.
        let plain = tempfile::tempdir().unwrap();
        let plain = Gateway::open(plain.path()).unwrap();
        assert!(!plain.sealed);
        // An agent is offered to prepare an extension only where it is kept.
        for (gateway, prepares) in [(gateway, false), (plain, true)] {
            let listed = async |body| {
                let id = Id::new_v4();
                gateway.request(Request { id, body }).await.body
            };
            let title = Id::new_v4().to_string();
            let mode = Mode::Code;
            let Reply::Thread(thread) = listed(Command::CreateThread { title, mode }).await else {
                panic!("no conversation");
            };
            let Reply::Tools(list) = listed(Command::ListTools { thread: thread.id }).await else {
                panic!("no tools");
            };
            let named = |name| list.tools.iter().any(|tool| tool.name == name);
            assert_eq!(named(crate::propose_tool::NAME), prepares);
            assert!(named(crate::extension_list_tool::NAME));
        }
    }

    /// ENV-017: the main profile's providers come only from the main broker;
    /// a settings edit can neither add, change nor remove one.
    #[tokio::test]
    async fn settings_edits_keep_the_shared_providers_as_listed() {
        let shared = ProviderConfig {
            id: Id::new_v4(),
            label: "Main".into(),
            base_url: "https://api.example.com/v1".into(),
            credential: Some("main-key".into()),
            api: ProviderApi::OpenAi,
            shared: true,
        };
        let save = |gateway: &Gateway, settings: Settings| {
            let gateway = gateway.clone();
            async move {
                gateway
                    .request(Request {
                        id: Id::new_v4(),
                        body: Command::SaveSettings(Box::new(settings)),
                    })
                    .await
                    .body
            }
        };
        let directory = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(directory.path()).unwrap();
        gateway
            .lock()
            .unwrap()
            .state
            .settings
            .providers
            .push(shared.clone());
        // Removing it and choosing it as the default keeps both.
        let mut settings = gateway.snapshot().unwrap().settings;
        settings.providers.clear();
        settings.default_model = Some(ModelKey {
            provider: shared.id,
            model: "m".into(),
        });
        assert!(matches!(save(&gateway, settings).await, Reply::Ok));
        let settings = gateway.snapshot().unwrap().settings;
        assert_eq!(settings.providers, std::slice::from_ref(&shared));
        assert!(settings.default_model.is_some());
        // Changing it, even unmarked, or forging another, changes nothing.
        let mut edited = settings.clone();
        edited.providers[0].credential = Some("other".into());
        edited.providers[0].shared = false;
        edited.providers.push(ProviderConfig {
            id: Id::new_v4(),
            ..shared.clone()
        });
        assert!(matches!(save(&gateway, edited).await, Reply::Ok));
        assert_eq!(
            gateway.snapshot().unwrap().settings.providers,
            std::slice::from_ref(&shared)
        );
        // Outside an environment, sync lists nothing and leaves it alone.
        gateway.sync_shared_providers().await.unwrap();
        assert_eq!(
            gateway.snapshot().unwrap().settings.providers,
            std::slice::from_ref(&shared)
        );
        // While it cannot be listed, an unrelated edit keeps its default.
        gateway.replace_shared_providers(vec![]).unwrap();
        let mut settings = gateway.snapshot().unwrap().settings;
        settings.prompts[0].prompt = "edited".into();
        assert!(matches!(save(&gateway, settings).await, Reply::Ok));
        assert_eq!(
            gateway
                .snapshot()
                .unwrap()
                .settings
                .default_model
                .map(|key| key.provider),
            Some(shared.id)
        );
    }

    /// ENV-017: a sealed gateway that cannot list the main profile's
    /// providers drops them; its own stay.
    #[tokio::test]
    async fn shared_providers_are_dropped_when_they_cannot_be_listed() {
        let directory = tempfile::tempdir().unwrap();
        let key = crate::store::StoreKey::new(format!(
            "{}{}",
            Id::new_v4().simple(),
            Id::new_v4().simple()
        ))
        .unwrap();
        let gateway = Gateway::open_sealed(directory.path(), &key).unwrap();
        let provider = |shared| ProviderConfig {
            id: Id::new_v4(),
            label: "P".into(),
            base_url: "http://127.0.0.1:8080/v1".into(),
            credential: None,
            api: ProviderApi::OpenAi,
            shared,
        };
        let own = provider(false);
        gateway
            .lock()
            .unwrap()
            .state
            .settings
            .providers
            .extend([own.clone(), provider(true)]);
        // No broker answers here.
        assert!(gateway.sync_shared_providers().await.is_err());
        assert_eq!(gateway.snapshot().unwrap().settings.providers, [own]);
    }

    /// ENV-022: runs in progress when an environment locks are recorded as
    /// stopped by the lock, kept through the restart that follows unlock,
    /// and cleared by the conversation's next run, never resumed unasked.
    #[tokio::test]
    async fn a_lock_records_the_runs_it_stops() {
        use a206_core::{Mode, Thread};
        let directory = tempfile::tempdir().unwrap();
        let key = crate::store::StoreKey::new("c".repeat(64)).unwrap();
        let gateway = Gateway::open_sealed(directory.path(), &key).unwrap();
        let (running, idle) = {
            let mut store = gateway.lock().unwrap();
            let mut running = Thread::new(Id::new_v4().to_string(), Mode::Chat);
            running.state = RunState::Running;
            let idle = Thread::new(Id::new_v4().to_string(), Mode::Chat);
            let ids = (running.id, idle.id);
            store.state.threads.extend([running, idle]);
            store.persist(None).unwrap();
            ids
        };
        assert_eq!(gateway.record_lock().unwrap(), 1);
        // Locked, it answers no reads while it stops.
        let reply = gateway
            .request(Request {
                id: Id::new_v4(),
                body: Command::Snapshot,
            })
            .await;
        let Reply::Error(report) = reply.body else {
            panic!("a locked gateway answered a snapshot");
        };
        assert!(report.message.contains("locked"), "{}", report.message);
        drop(gateway);
        let gateway = Gateway::open_sealed(directory.path(), &key).unwrap();
        let store = gateway.lock().unwrap();
        let stopped = store.thread(running).unwrap();
        assert!(stopped.stopped_by_lock);
        assert_eq!(stopped.state, RunState::Failed);
        assert!(
            stopped
                .error
                .as_ref()
                .unwrap()
                .message
                .contains("environment locked")
        );
        assert!(!store.thread(idle).unwrap().stopped_by_lock);
    }

    #[tokio::test]
    async fn committed_shutdown_survives_a_lost_acknowledgement() {
        let directory = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(directory.path()).unwrap();
        let (mut client, server) = tokio::io::duplex(1024);
        let (read, write) = tokio::io::split(server);
        let worker = tokio::spawn(serve_connection(gateway.clone(), read, write));
        transport::write_frame(
            &mut client,
            &Request {
                id: Id::new_v4(),
                body: Command::Shutdown,
            },
        )
        .await
        .unwrap();
        drop(client);
        tokio::time::timeout(std::time::Duration::from_secs(3), gateway.stop.cancelled())
            .await
            .unwrap();
        assert!(crate::service::is_stopped(directory.path()));
        assert!(worker.await.unwrap().is_err());
    }

    #[tokio::test]
    async fn unknown_command_returns_protocol_error_without_dropping_connection() {
        #[derive(serde::Serialize)]
        enum FutureCommand {
            NotYetKnown { value: u32 },
        }

        let directory = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(directory.path()).unwrap();
        let (mut client, server) = tokio::io::duplex(4096);
        let (read, write) = tokio::io::split(server);
        let worker = tokio::spawn(serve_connection(gateway.clone(), read, write));

        let unknown_id = Id::new_v4();
        transport::write_frame(
            &mut client,
            &Request {
                id: unknown_id,
                body: FutureCommand::NotYetKnown { value: 7 },
            },
        )
        .await
        .unwrap();
        let response: Response<Reply> = transport::read_frame(&mut client)
            .await
            .unwrap()
            .expect("structured error reply for unknown command");
        assert_eq!(response.id, unknown_id);
        let Reply::Error(report) = response.body else {
            panic!("expected Reply::Error, got {:?}", response.body);
        };
        assert_eq!(report.kind, ErrorKind::Protocol);
        assert_eq!(report.correlation, Some(unknown_id));
        assert!(
            report.message.contains("restart the gateway"),
            "unexpected message: {}",
            report.message
        );

        // The connection must remain usable for subsequent known commands.
        let status_id = Id::new_v4();
        transport::write_frame(
            &mut client,
            &Request {
                id: status_id,
                body: Command::GatewayStatus,
            },
        )
        .await
        .unwrap();
        let followup: Response<Reply> = transport::read_frame(&mut client)
            .await
            .unwrap()
            .expect("status reply on surviving connection");
        assert_eq!(followup.id, status_id);
        assert!(matches!(followup.body, Reply::Gateway(_)));

        // Truly malformed MessagePack (not a valid Request envelope) must still
        // terminate the connection with an error.
        let mut corrupt = Vec::with_capacity(a206_protocol::HEADER + 1);
        corrupt.extend_from_slice(b"A206");
        corrupt.extend_from_slice(&a206_protocol::VERSION.to_be_bytes());
        corrupt.extend_from_slice(&1u32.to_be_bytes());
        corrupt.push(0xc1);
        tokio::io::AsyncWriteExt::write_all(&mut client, &corrupt)
            .await
            .unwrap();
        drop(client);
        assert!(worker.await.unwrap().is_err());

        // A valid MessagePack map missing the `body` field is malformed, not
        // an unknown command variant, and must also close the connection.
        #[derive(serde::Serialize)]
        struct MissingBody {
            id: Id,
        }
        let (mut client2, server2) = tokio::io::duplex(4096);
        let (read2, write2) = tokio::io::split(server2);
        let worker2 = tokio::spawn(serve_connection(gateway.clone(), read2, write2));
        transport::write_frame(&mut client2, &MissingBody { id: Id::new_v4() })
            .await
            .unwrap();
        drop(client2);
        assert!(worker2.await.unwrap().is_err());
    }

    #[tokio::test]
    async fn message_search_reads_live_state_and_refuses_empty_queries() {
        let directory = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(directory.path()).unwrap();
        let term = Id::new_v4().simple().to_string();
        let add = |at| {
            let mut store = gateway.lock().unwrap();
            let mut thread = Thread::new(Id::new_v4().to_string(), Mode::Chat);
            thread.messages.push(a206_core::Message::new(
                a206_core::Role::Assistant,
                format!("{} {term}", Id::new_v4()),
                at,
                thread.backend,
            ));
            store.state.threads.push(thread);
            store.persist(None).unwrap();
        };
        add(1);
        let id = Id::new_v4();
        let search = || {
            gateway.request(Request {
                id,
                body: Command::SearchMessages {
                    query: term.to_uppercase(),
                    limit: a206_core::search::MAX_HITS,
                },
            })
        };
        let Reply::Messages(first) = search().await.body else {
            panic!("search failed");
        };
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].matched, term);
        // Searches are not journaled: the same request ID sees new messages.
        add(2);
        let Reply::Messages(second) = search().await.body else {
            panic!("search failed");
        };
        assert_eq!(second.iter().map(|hit| hit.at).collect::<Vec<_>>(), [2, 1]);
        let request = Id::new_v4();
        let reply = gateway
            .request(Request {
                id: request,
                body: Command::SearchMessages {
                    query: " ".into(),
                    limit: 1,
                },
            })
            .await
            .body;
        assert!(
            matches!(reply, Reply::Error(ref report)
                if report.kind == ErrorKind::InvalidRequest && report.correlation == Some(request)),
            "{reply:?}"
        );
    }

    #[tokio::test]
    async fn activity_pages_newest_first_without_progress_notices() {
        let directory = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(directory.path()).unwrap();
        let names: Vec<String> = (0..5).map(|_| Id::new_v4().to_string()).collect();
        {
            let mut store = gateway.lock().unwrap();
            for name in &names {
                store
                    .persist(Some(EventKind::ExtensionChanged { id: name.clone() }))
                    .unwrap();
                store
                    .persist(Some(EventKind::ThreadChanged { id: Id::new_v4() }))
                    .unwrap();
                store
                    .persist(Some(EventKind::DownloadChanged(Download {
                        id: Id::new_v4(),
                        name: Id::new_v4().to_string(),
                        source: String::new(),
                        received: 0,
                        total: None,
                        state: DownloadState::Running,
                        error: None,
                        sha256: None,
                        failure: None,
                        joshua_instance: None,
                        group: None,
                        resumable: false,
                        transport: DownloadTransport::Http,
                        peers: None,
                    })))
                    .unwrap();
            }
        }
        let gateway = &gateway;
        let page = |before| async move {
            let Reply::Activity(page) = gateway
                .request(Request {
                    id: Id::new_v4(),
                    body: Command::Activity { before, limit: 2 },
                })
                .await
                .body
            else {
                panic!("activity failed");
            };
            page
        };
        let mut seen = Vec::new();
        let mut before = None;
        loop {
            let current = page(before).await;
            assert!(current.events.len() <= 2);
            for event in &current.events {
                let EventKind::ExtensionChanged { id } = &event.kind else {
                    panic!("progress notice in activity: {event:?}");
                };
                seen.push(id.clone());
            }
            if !current.more {
                break;
            }
            before = current.events.last().map(|event| event.sequence);
        }
        assert_eq!(seen, names.iter().rev().cloned().collect::<Vec<_>>());
        // A zero limit still returns the cursor its `more` promises.
        let Reply::Activity(zero) = gateway
            .request(Request {
                id: Id::new_v4(),
                body: Command::Activity {
                    before: None,
                    limit: 0,
                },
            })
            .await
            .body
        else {
            panic!("activity failed");
        };
        assert!(zero.more && zero.events.len() == 1);
    }

    #[tokio::test]
    async fn creating_and_renaming_a_conversation_are_activity() {
        let directory = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(directory.path()).unwrap();
        let run = |body| {
            let gateway = &gateway;
            async move {
                gateway
                    .request(Request {
                        id: Id::new_v4(),
                        body,
                    })
                    .await
                    .body
            }
        };
        let Reply::Thread(thread) = run(Command::CreateThread {
            title: Id::new_v4().to_string(),
            mode: Mode::Chat,
        })
        .await
        else {
            panic!("create failed");
        };
        let id = thread.id;
        assert_eq!(
            run(Command::RenameThread {
                id,
                title: Id::new_v4().to_string(),
            })
            .await,
            Reply::Ok
        );
        let Reply::Activity(page) = run(Command::Activity {
            before: None,
            limit: 10,
        })
        .await
        else {
            panic!("activity failed");
        };
        let kinds: Vec<_> = page.events.into_iter().map(|event| event.kind).collect();
        assert_eq!(
            kinds,
            [
                EventKind::ThreadRenamed { id },
                EventKind::ThreadCreated { id }
            ]
        );
    }

    #[tokio::test]
    async fn managed_joshua_connection_cannot_be_repointed_or_removed() {
        let directory = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(directory.path()).unwrap();
        let provider = ProviderPreset::builtins()[0].configure("http://127.0.0.1:9876/v1".into());
        {
            let mut store = gateway.lock().unwrap();
            store.state.settings.providers.push(provider.clone());
            store.state.managed_joshua_provider = Some(provider.id);
            store.persist(None).unwrap();
        }
        let mut rename = gateway.snapshot().unwrap().settings;
        rename.providers[0].label = Id::new_v4().to_string();
        assert_eq!(
            gateway
                .request(Request {
                    id: Id::new_v4(),
                    body: Command::SaveSettings(Box::new(rename))
                })
                .await
                .body,
            Reply::Ok
        );
        let before = gateway.snapshot().unwrap();
        for edit in ["endpoint", "protocol", "credentials", "remove"] {
            let mut settings = before.settings.clone();
            match edit {
                "endpoint" => settings.providers[0].base_url = "http://127.0.0.1:9877/v1".into(),
                "protocol" => settings.providers[0].api = ProviderApi::Anthropic,
                "credentials" => settings.providers[0].credential = Some(Id::new_v4().to_string()),
                "remove" => settings.providers.clear(),
                _ => unreachable!(),
            }
            let request = Id::new_v4();
            let reply = gateway
                .request(Request {
                    id: request,
                    body: Command::SaveSettings(Box::new(settings)),
                })
                .await
                .body;
            // The rejection reaches the client intact and names its request.
            assert!(
                matches!(reply, Reply::Error(ref report)
                    if report.message.contains("stop managed Joshua")
                        && report.correlation == Some(request)),
                "{reply:?}"
            );
            assert_eq!(gateway.snapshot().unwrap(), before);
        }
    }
    #[tokio::test]
    async fn program_directories_are_saved_canonically_or_refused_intact() {
        let directory = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(directory.path()).unwrap();
        let tools = tempfile::tempdir().unwrap();
        let alias = tools.path().with_extension(Id::new_v4().to_string());
        std::os::unix::fs::symlink(tools.path(), &alias).unwrap();
        let save = |settings: Settings| {
            gateway.request(Request {
                id: Id::new_v4(),
                body: Command::SaveSettings(Box::new(settings)),
            })
        };
        let mut settings = gateway.snapshot().unwrap().settings;
        settings.program_directories = vec![alias.clone()];
        assert_eq!(save(settings).await.body, Reply::Ok);
        let saved = gateway.snapshot().unwrap();
        assert_eq!(
            saved.settings.program_directories,
            [std::fs::canonicalize(tools.path()).unwrap()]
        );
        // Gateway state cannot be offered to commands; nothing changes.
        let mut settings = saved.settings.clone();
        settings
            .program_directories
            .push(directory.path().join("."));
        let reply = save(settings).await.body;
        assert!(
            matches!(reply, Reply::Error(ref report)
                if report.kind == ErrorKind::PermissionDenied
                    && report.message.contains("program directory")),
            "{reply:?}"
        );
        assert_eq!(gateway.snapshot().unwrap(), saved);
        std::fs::remove_file(alias).unwrap();
    }
    #[tokio::test]
    async fn partial_downloads_are_cleaned_on_errors_cancellation_and_publication() {
        use axum::{Router, body::Body, routing::get};
        let payload = Id::new_v4().to_string();
        let sent = payload.clone();
        let waiting = payload.clone();
        let broken = payload.clone();
        let fail = Arc::new(tokio::sync::Notify::new());
        let release = fail.clone();
        let router = Router::new()
            .route(
                "/data",
                get(move || {
                    let data = sent.clone();
                    async move { data }
                }),
            )
            .route(
                "/waiting",
                get(move || {
                    let data = waiting.clone();
                    async move {
                        Body::from_stream(
                            futures_util::stream::once(
                                async move { Ok::<_, std::io::Error>(data) },
                            )
                            .chain(futures_util::stream::pending()),
                        )
                    }
                }),
            )
            .route(
                "/broken",
                get(move || {
                    let data = broken.clone();
                    let release = release.clone();
                    async move {
                        Body::from_stream(
                            futures_util::stream::once(
                                async move { Ok::<_, std::io::Error>(data) },
                            )
                            .chain(futures_util::stream::once(
                                async move {
                                    release.notified().await;
                                    Err::<String, _>(std::io::Error::other("interrupted transfer"))
                                },
                            )),
                        )
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let root = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(root.path()).unwrap();
        for scenario in ["integrity", "network", "cancel", "collision", "complete"] {
            let directory = tempfile::tempdir().unwrap();
            let job = Download {
                id: Id::new_v4(),
                name: Id::new_v4().to_string(),
                source: address.to_string(),
                received: 0,
                total: None,
                state: DownloadState::Queued,
                error: None,
                sha256: (scenario == "integrity").then(|| "0".repeat(64)),
                failure: None,
                joshua_instance: None,
                group: None,
                resumable: false,
                transport: DownloadTransport::Http,
                peers: None,
            };
            gateway.lock().unwrap().state.downloads.push(job.clone());
            if scenario == "collision" {
                std::fs::write(directory.path().join(&job.name), "existing").unwrap();
            }
            let path = match scenario {
                "network" => "broken",
                "cancel" => "waiting",
                _ => "data",
            };
            let response = reqwest::get(format!("http://{address}/{path}"))
                .await
                .unwrap();
            let worker = gateway.clone();
            let download = job.clone();
            let target = directory.path().to_owned();
            let task = tokio::spawn(async move {
                worker.transfer_response(&download, &target, response).await
            });
            if matches!(scenario, "network" | "cancel") {
                tokio::time::timeout(std::time::Duration::from_secs(3), async {
                    loop {
                        if std::fs::read_dir(directory.path())
                            .unwrap()
                            .any(|entry| entry.unwrap().metadata().unwrap().len() > 0)
                        {
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                })
                .await
                .unwrap();
            }
            if scenario == "cancel" {
                task.abort();
                assert!(task.await.unwrap_err().is_cancelled());
            } else {
                if scenario == "network" {
                    fail.notify_one();
                }
                let result = tokio::time::timeout(std::time::Duration::from_secs(3), task)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    result.is_ok(),
                    scenario == "complete",
                    "{scenario}: {result:?}"
                );
            }
            let files: Vec<_> = std::fs::read_dir(directory.path())
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            if matches!(scenario, "collision" | "complete") {
                assert_eq!(files, vec![std::ffi::OsString::from(&job.name)]);
                assert_eq!(
                    std::fs::read_to_string(directory.path().join(&job.name)).unwrap(),
                    if scenario == "collision" {
                        "existing"
                    } else {
                        &payload
                    }
                );
            } else {
                assert!(files.is_empty(), "{scenario}: {files:?}");
            }
        }
        server.abort();
    }
    #[tokio::test]
    async fn command_replay_creates_only_one_thread() {
        let dir = tempfile::tempdir().unwrap();
        let g = Gateway::open(dir.path()).unwrap();
        let id = Id::new_v4();
        let body = Command::CreateThread {
            title: "Work".into(),
            mode: Mode::Code,
        };
        let a = g
            .request(Request {
                id,
                body: body.clone(),
            })
            .await;
        let b = g.request(Request { id, body }).await;
        assert_eq!(a.body, b.body);
        assert_eq!(g.snapshot().unwrap().threads.len(), 1);
    }
    #[tokio::test]
    async fn rejected_commands_reach_the_client_with_their_kind() {
        let dir = tempfile::tempdir().unwrap();
        let g = Gateway::open(dir.path()).unwrap();
        for (body, kind) in [
            (
                Command::CreateThread {
                    title: " ".into(),
                    mode: Mode::Code,
                },
                ErrorKind::InvalidRequest,
            ),
            (
                Command::RenameThread {
                    id: Id::new_v4(),
                    title: "Work".into(),
                },
                ErrorKind::NotFound,
            ),
            (
                Command::CancelRun {
                    thread: Id::new_v4(),
                },
                ErrorKind::NotFound,
            ),
            (
                Command::CancelRunOf {
                    thread: Id::new_v4(),
                    message: Id::new_v4(),
                },
                ErrorKind::NotFound,
            ),
        ] {
            let id = Id::new_v4();
            let response = g.request(Request { id, body }).await;
            let Reply::Error(report) = response.body else {
                panic!("an invalid command must be rejected");
            };
            assert_eq!(report.kind, kind, "{report:#}");
            assert_eq!(report.correlation, Some(id));
        }
    }
    #[test]
    fn document_scope_rejects_escape() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("project")).unwrap();
        std::fs::write(dir.path().join("outside"), "private").unwrap();
        assert!(scoped_path(&dir.path().join("project"), "../outside").is_err());
    }
    #[tokio::test]
    async fn gateway_status_reports_build_id_and_drain_blocks_new_work_but_allows_inflight_controls()
     {
        let dir = tempfile::tempdir().unwrap();
        let g = Gateway::open(dir.path()).unwrap();
        async fn status(g: &Gateway) -> GatewayInfo {
            let reply = g
                .request(Request {
                    id: Id::new_v4(),
                    body: Command::GatewayStatus,
                })
                .await
                .body;
            let Reply::Gateway(info) = reply else {
                panic!("expected GatewayStatus reply, got {reply:?}");
            };
            info
        }
        let initial = status(&g).await;
        assert_eq!(initial.build.as_deref(), Some(a206_core::BUILD_ID));
        // The gateway's id is the one saved in its data directory (GW-024).
        let saved = std::fs::read_to_string(dir.path().join(identity::FILE)).unwrap();
        assert_eq!(
            initial.identity.map(|id| id.to_string()),
            Some(saved.trim().to_owned())
        );
        assert_eq!(initial.accepting_work, Some(true));

        // Drain stops new work while keeping GatewayStatus and in-flight controls reachable.
        assert_eq!(
            g.request(Request {
                id: Id::new_v4(),
                body: Command::Drain,
            })
            .await
            .body,
            Reply::Ok
        );
        assert_eq!(status(&g).await.accepting_work, Some(false));

        let create_reply = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::CreateThread {
                    title: "Blocked".into(),
                    mode: Mode::Chat,
                },
            })
            .await
            .body;
        let Reply::Error(report) = create_reply else {
            panic!("new work must be rejected while draining");
        };
        assert_eq!(report.kind, ErrorKind::Unavailable);

        // In-flight controls (e.g. CancelRun) bypass the graceful drain gate and reach the handler.
        let cancel_reply = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::CancelRun {
                    thread: Id::new_v4(),
                },
            })
            .await
            .body;
        let Reply::Error(report) = cancel_reply else {
            panic!("unknown thread cancel should return NotFound, not Draining");
        };
        assert_eq!(report.kind, ErrorKind::NotFound);

        // CancelDrain reopens admission.
        assert_eq!(
            g.request(Request {
                id: Id::new_v4(),
                body: Command::CancelDrain,
            })
            .await
            .body,
            Reply::Ok
        );
        assert_eq!(status(&g).await.accepting_work, Some(true));
        let Reply::Thread(_) = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::CreateThread {
                    title: "Allowed".into(),
                    mode: Mode::Chat,
                },
            })
            .await
            .body
        else {
            panic!("new work should be admitted after CancelDrain");
        };

        // Drain followed by Shutdown succeeds, and CancelDrain afterwards is refused.
        assert_eq!(
            g.request(Request {
                id: Id::new_v4(),
                body: Command::Drain,
            })
            .await
            .body,
            Reply::Ok
        );
        assert_eq!(
            g.request(Request {
                id: Id::new_v4(),
                body: Command::Shutdown,
            })
            .await
            .body,
            Reply::Ok
        );
        let Reply::Error(report) = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::CancelDrain,
            })
            .await
            .body
        else {
            panic!("CancelDrain must be refused after Shutdown");
        };
        assert_eq!(report.kind, ErrorKind::Conflict);
    }

    #[tokio::test]
    async fn drain_defers_due_one_shot_jobs_and_tracks_messenger_turn_delivery() {
        use crate::messengers::Host;
        let dir = tempfile::tempdir().unwrap();
        let g = Gateway::open(dir.path()).unwrap();
        async fn status(g: &Gateway) -> GatewayInfo {
            let reply = g
                .request(Request {
                    id: Id::new_v4(),
                    body: Command::GatewayStatus,
                })
                .await
                .body;
            let Reply::Gateway(info) = reply else {
                panic!("expected GatewayStatus reply, got {reply:?}");
            };
            info
        }

        // Create a thread and a one-shot scheduled job.
        let Reply::Thread(thread) = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::CreateThread {
                    title: "Sched".into(),
                    mode: Mode::Chat,
                },
            })
            .await
            .body
        else {
            panic!("expected created thread");
        };
        let due = crate::provider::now().saturating_add(60);
        let Reply::Job(job) = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::ScheduleJob {
                    name: "once".into(),
                    thread: thread.id,
                    text: "ping".into(),
                    kind: JobKind::Message,
                    schedule: Schedule::At { at: due },
                },
            })
            .await
            .body
        else {
            panic!("expected scheduled job");
        };

        // Start a messenger turn (simulating outbound reply delivery still in flight
        // after the model run finishes) before draining.
        let turn_guard = g
            .begin_turn()
            .unwrap()
            .expect("turn should be admitted before drain");
        let mid = status(&g).await;
        assert_eq!(mid.active_runs, 0);
        assert_eq!(mid.active_background, 1);
        assert_eq!(mid.active_work(), 1);

        // Drain the gateway.
        assert_eq!(
            g.request(Request {
                id: Id::new_v4(),
                body: Command::Drain,
            })
            .await
            .body,
            Reply::Ok
        );

        // New messenger turns are deferred while draining, and the in-flight
        // turn's outbound delivery keeps active_work() > 0.
        assert!(g.begin_turn().unwrap().is_none());
        assert_eq!(status(&g).await.active_work(), 1);

        // Advancing past the one-shot job's due time during drain must leave it
        // enabled and unadvanced so it is never lost.
        assert_eq!(g.run_due_jobs(due + 10).unwrap(), None);
        let kept = g
            .snapshot()
            .unwrap()
            .jobs
            .into_iter()
            .find(|j| j.id == job.id)
            .unwrap();
        assert!(kept.enabled, "one-shot job must stay enabled during drain");
        assert_eq!(kept.next, Some(due));
        assert!(
            kept.last.is_none(),
            "one-shot job must not record a refusal"
        );

        // Releasing the messenger turn guard (delivery finished) brings active_work to 0.
        drop(turn_guard);
        assert_eq!(status(&g).await.active_background, 0);
        assert_eq!(status(&g).await.active_work(), 0);

        // Cancelling drain allows the pending one-shot job to advance and run once.
        assert_eq!(
            g.request(Request {
                id: Id::new_v4(),
                body: Command::CancelDrain,
            })
            .await
            .body,
            Reply::Ok
        );
        let _ = g.run_due_jobs(due + 10).unwrap();
        let ran = g
            .snapshot()
            .unwrap()
            .jobs
            .into_iter()
            .find(|j| j.id == job.id)
            .unwrap();
        assert!(
            !ran.enabled,
            "one-shot job should disable once actually run"
        );
        assert!(ran.last.is_some(), "one-shot job should record its run");
    }

    #[tokio::test]
    async fn joshua_instances_support_multiple_hosts_and_refuse_port_collisions() {
        let root = tempfile::tempdir().unwrap();
        let g = Gateway::open(root.path()).unwrap();

        let local_id = Id::new_v4();
        let remote_id = Id::new_v4();

        let local_cfg = JoshuaInstanceConfig {
            id: local_id,
            name: "Local Engine".into(),
            host: JoshuaHost::Local,
            embedded: false,
            local_port: 18331,
            models_dir: root.path().join("models").to_string_lossy().into_owned(),
            options: JoshuaServeOptions::default(),
            credential: None,
            auto_register_provider: true,
            build_backends: None,
            expose: None,
        };
        let reply = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::SaveJoshuaInstance {
                    config: local_cfg.clone(),
                },
            })
            .await
            .body;
        assert!(matches!(reply, Reply::JoshuaInstance(_)));

        // Duplicate local_port on a second instance is refused with Conflict.
        let colliding = JoshuaInstanceConfig {
            id: remote_id,
            name: "Remote GPU".into(),
            host: JoshuaHost::Ssh {
                endpoint: "ssh://user@gpu-box.example".into(),
                remote_port: 8331,
            },
            embedded: false,
            local_port: 18331,
            models_dir: "~/models".into(),
            options: JoshuaServeOptions::default(),
            credential: None,
            auto_register_provider: true,
            build_backends: None,
            expose: None,
        };
        let err = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::SaveJoshuaInstance { config: colliding },
            })
            .await
            .body;
        assert!(
            matches!(err, Reply::Error(ref r) if r.kind == ErrorKind::Conflict),
            "expected Conflict for duplicate port, got {err:?}"
        );

        // Distinct local_port succeeds and both instances coexist.
        let remote_cfg = JoshuaInstanceConfig {
            id: remote_id,
            name: "Remote GPU".into(),
            host: JoshuaHost::Ssh {
                endpoint: "ssh://user@gpu-box.example".into(),
                remote_port: 8331,
            },
            embedded: false,
            local_port: 18332,
            models_dir: "~/models".into(),
            options: JoshuaServeOptions {
                device: Some("cuda".into()),
                n_ctx: Some(8192),
                ..Default::default()
            },
            credential: None,
            auto_register_provider: true,
            build_backends: None,
            expose: None,
        };
        let reply = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::SaveJoshuaInstance { config: remote_cfg },
            })
            .await
            .body;
        assert!(matches!(reply, Reply::JoshuaInstance(_)));
        assert_eq!(g.snapshot().unwrap().joshua_instances.len(), 2);

        // Deleting a stopped instance removes it cleanly.
        let del = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::DeleteJoshuaInstance { id: remote_id },
            })
            .await
            .body;
        assert_eq!(del, Reply::Ok);
        assert_eq!(g.snapshot().unwrap().joshua_instances.len(), 1);
    }

    #[tokio::test]
    async fn joshua_auto_registered_provider_survives_offline_refresh_and_gateway_reopen() {
        let root = tempfile::tempdir().unwrap();
        let g = Gateway::open(root.path()).unwrap();
        let id = Id::new_v4();
        let unused_port = {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            l.local_addr().unwrap().port()
        };
        let cfg = JoshuaInstanceConfig {
            id,
            name: "Persistent External".into(),
            host: JoshuaHost::Local,
            embedded: false,
            local_port: unused_port,
            models_dir: root.path().to_string_lossy().into_owned(),
            options: JoshuaServeOptions::default(),
            credential: None,
            auto_register_provider: true,
            build_backends: None,
            expose: None,
        };
        let Reply::JoshuaInstance(saved) = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::SaveJoshuaInstance { config: cfg },
            })
            .await
            .body
        else {
            panic!("expected JoshuaInstance");
        };
        let provider_id = saved.provider_id.expect("auto-registered provider id");

        // Attach a thread model selection + grant referencing the Joshua provider.
        let model_key = ModelKey {
            provider: provider_id,
            model: format!("m-{}", Id::new_v4().simple()),
        };
        let thread_id = {
            let mut store = g.lock().unwrap();
            let mut thread = Thread::new("Joshua chat".into(), Mode::Chat);
            thread.model = Some(model_key.clone());
            thread.grant.models.insert(model_key.clone());
            let tid = thread.id;
            store.state.threads.push(thread);
            store.persist(None).unwrap();
            tid
        };

        // Probing an offline instance must NOT wipe its configuration-owned provider or thread selection.
        let Reply::JoshuaInstance(refreshed) = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::RefreshJoshuaInstance { id },
            })
            .await
            .body
        else {
            panic!("expected JoshuaInstance");
        };
        assert_eq!(refreshed.provider_id, Some(provider_id));
        let snap = g.snapshot().unwrap();
        assert!(snap.settings.providers.iter().any(|p| p.id == provider_id));
        assert_eq!(
            snap.threads
                .iter()
                .find(|t| t.id == thread_id)
                .unwrap()
                .model,
            Some(model_key.clone())
        );

        // Reopening the gateway (running reset_runtime_joshua) must preserve the provider & selections.
        drop(g);
        // Saving started a detached catalog refresh that holds its own copy
        // of the gateway, and so the profile lock, until its probe of the
        // unused port gives up; on a slow runner that outlasts `drop(g)`.
        let reopened = {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            loop {
                match Gateway::open(root.path()) {
                    Err(StoreError::Owned(error))
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && std::time::Instant::now() < deadline =>
                    {
                        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    }
                    other => break other.unwrap(),
                }
            }
        };
        let snap2 = reopened.snapshot().unwrap();
        let inst2 = snap2
            .joshua_instances
            .iter()
            .find(|i| i.config.id == id)
            .expect("reopened instance");
        assert_eq!(inst2.provider_id, Some(provider_id));
        assert!(snap2.settings.providers.iter().any(|p| p.id == provider_id));
        let thread2 = snap2.threads.iter().find(|t| t.id == thread_id).unwrap();
        assert_eq!(thread2.model, Some(model_key.clone()));
        assert!(thread2.grant.models.contains(&model_key));
    }

    #[tokio::test]
    async fn joshua_disabling_auto_register_retires_auto_created_provider_and_leaves_others() {
        let root = tempfile::tempdir().unwrap();
        let g = Gateway::open(root.path()).unwrap();

        // Add an unrelated manual provider that must remain untouched.
        let manual_id = Id::new_v4();
        {
            let mut store = g.lock().unwrap();
            store.state.settings.providers.push(ProviderConfig {
                id: manual_id,
                label: "Manual".into(),
                base_url: "http://127.0.0.1:9999/v1".into(),
                credential: None,
                api: ProviderApi::default(),
                shared: false,
            });
            store.persist(None).unwrap();
        }

        let id = Id::new_v4();
        let mut cfg = JoshuaInstanceConfig {
            id,
            name: "Opt Out Engine".into(),
            host: JoshuaHost::Local,
            embedded: false,
            local_port: 18345,
            models_dir: root.path().to_string_lossy().into_owned(),
            options: JoshuaServeOptions::default(),
            credential: None,
            auto_register_provider: true,
            build_backends: None,
            expose: None,
        };
        let Reply::JoshuaInstance(saved) = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::SaveJoshuaInstance {
                    config: cfg.clone(),
                },
            })
            .await
            .body
        else {
            panic!("expected JoshuaInstance");
        };
        let auto_provider = saved.provider_id.expect("auto-created provider");
        assert!(
            g.snapshot()
                .unwrap()
                .settings
                .providers
                .iter()
                .any(|p| p.id == auto_provider)
        );

        // Turn off auto_register_provider before first start -> retires the auto-created provider.
        cfg.auto_register_provider = false;
        let Reply::JoshuaInstance(updated) = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::SaveJoshuaInstance { config: cfg },
            })
            .await
            .body
        else {
            panic!("expected JoshuaInstance");
        };
        assert_eq!(updated.provider_id, None);
        let snap = g.snapshot().unwrap();
        assert!(
            !snap
                .settings
                .providers
                .iter()
                .any(|p| p.id == auto_provider)
        );
        assert!(snap.settings.providers.iter().any(|p| p.id == manual_id));
    }

    #[tokio::test]
    async fn joshua_port_change_invalidates_catalog_while_label_edit_retains_it() {
        use axum::{Json, Router, routing::get};
        use serde_json::json;
        use tokio::net::TcpListener;

        let model_id = format!("port-model-{}", Id::new_v4().simple());
        let model_for_list = model_id.clone();
        let app = Router::new().route(
            "/v1/models",
            get(move || {
                let id = model_for_list.clone();
                async move { Json(json!({ "data": [{ "id": id, "context_length": 4096 }] })) }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let live_port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            drop(axum::serve(listener, app).await);
        });
        let dead_port = {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            l.local_addr().unwrap().port()
        };

        let root = tempfile::tempdir().unwrap();
        let g = Gateway::open(root.path()).unwrap();
        let id = Id::new_v4();
        let mut cfg = JoshuaInstanceConfig {
            id,
            name: "Port A".into(),
            host: JoshuaHost::Local,
            embedded: false,
            local_port: live_port,
            models_dir: root.path().to_string_lossy().into_owned(),
            options: JoshuaServeOptions::default(),
            credential: None,
            auto_register_provider: true,
            build_backends: None,
            expose: None,
        };
        let Reply::JoshuaInstance(saved) = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::SaveJoshuaInstance {
                    config: cfg.clone(),
                },
            })
            .await
            .body
        else {
            panic!("expected JoshuaInstance");
        };
        let provider_id = saved.provider_id.expect("linked provider");

        // Wait for the detached catalog refresh to populate models from live_port.
        let mut populated = false;
        for _ in 0..40 {
            let snap = g.snapshot().unwrap();
            if snap.catalogs.iter().any(|c| {
                c.provider == provider_id && c.models.iter().any(|m| m.key.model == model_id)
            }) {
                populated = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(populated, "expected catalog to populate from live_port");

        // Label-only edit must retain the cached catalog immediately.
        cfg.name = "Port A Renamed".into();
        g.request(Request {
            id: Id::new_v4(),
            body: Command::SaveJoshuaInstance {
                config: cfg.clone(),
            },
        })
        .await;
        let snap_renamed = g.snapshot().unwrap();
        assert!(
            snap_renamed
                .catalogs
                .iter()
                .any(|c| c.provider == provider_id
                    && c.models.iter().any(|m| m.key.model == model_id)),
            "label-only edit should retain cached catalog"
        );

        // Changing the port to an offline port must invalidate the old catalog immediately.
        cfg.local_port = dead_port;
        g.request(Request {
            id: Id::new_v4(),
            body: Command::SaveJoshuaInstance { config: cfg },
        })
        .await;
        let snap_repointed = g.snapshot().unwrap();
        assert!(
            !snap_repointed
                .catalogs
                .iter()
                .any(|c| c.provider == provider_id),
            "port change must invalidate stale catalog in the same transaction"
        );
    }

    #[tokio::test]
    async fn joshua_refuses_to_stop_or_install_over_external_server() {
        use axum::{Json, Router, routing::get};
        use serde_json::json;
        use tokio::net::TcpListener;

        let model_id = format!("ext-{}", Id::new_v4().simple());
        let model_for_list = model_id.clone();
        let app = Router::new()
            .route(
                "/v1/models",
                get(move || {
                    let id = model_for_list.clone();
                    async move { Json(json!({ "data": [{ "id": id, "context_length": 4096 }] })) }
                }),
            )
            .route(
                "/status",
                get(|| async { Json(json!({ "version": "0.9.9-ext", "models": [] })) }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            drop(axum::serve(listener, app).await);
        });

        let root = tempfile::tempdir().unwrap();
        let g = Gateway::open(root.path()).unwrap();
        let id = Id::new_v4();
        let cfg = JoshuaInstanceConfig {
            id,
            name: "External Server".into(),
            host: JoshuaHost::Local,
            embedded: false,
            local_port: port,
            models_dir: root.path().to_string_lossy().into_owned(),
            options: JoshuaServeOptions::default(),
            credential: None,
            auto_register_provider: true,
            build_backends: None,
            expose: None,
        };
        g.request(Request {
            id: Id::new_v4(),
            body: Command::SaveJoshuaInstance { config: cfg },
        })
        .await;

        let refreshed = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::RefreshJoshuaInstance { id },
            })
            .await
            .body;
        let Reply::JoshuaInstance(inst) = refreshed else {
            panic!("expected JoshuaInstance, got {refreshed:?}");
        };
        assert!(inst.run_state.is_external());
        assert!(inst.models.iter().any(|m| m.id == model_id));
        assert!(inst.provider_id.is_some());

        // Stopping an externally-started server is refused with Conflict.
        let stop = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::StopJoshuaInstance { id },
            })
            .await
            .body;
        assert!(matches!(stop, Reply::Error(ref r) if r.kind == ErrorKind::Conflict));
        // Installing stays allowed: a build goes into its own root and never
        // replaces the executable an external server runs.
    }

    #[tokio::test]
    async fn delete_joshua_model_checks_live_status_before_unlinking() {
        use axum::{Json, Router, routing::get};
        use serde_json::json;
        use tokio::net::TcpListener;

        let root = tempfile::tempdir().unwrap();
        let models_dir = root.path().join("models");
        std::fs::create_dir_all(&models_dir).unwrap();
        let stem = format!("live-{}", Id::new_v4().simple());
        let file_name = format!("{stem}.gguf");
        let file_path = models_dir.join(&file_name);
        std::fs::write(&file_path, b"weights").unwrap();

        let stem_for_status = stem.clone();
        let app = Router::new()
            .route("/v1/models", get(|| async { Json(json!({ "data": [] })) }))
            .route(
                "/status",
                get(move || {
                    let id = stem_for_status.clone();
                    async move {
                        Json(json!({
                            "version": "0.9.9-live",
                            "models": [{ "id": id, "n_ctx": 4096, "backend": "cpu" }]
                        }))
                    }
                }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            drop(axum::serve(listener, app).await);
        });

        let g = Gateway::open(root.path()).unwrap();
        let id = Id::new_v4();
        g.request(Request {
            id: Id::new_v4(),
            body: Command::SaveJoshuaInstance {
                config: JoshuaInstanceConfig {
                    id,
                    name: "Live Engine".into(),
                    host: JoshuaHost::Local,
                    embedded: false,
                    local_port: port,
                    models_dir: models_dir.to_string_lossy().into_owned(),
                    options: JoshuaServeOptions::default(),
                    credential: None,
                    auto_register_provider: false,
                    build_backends: None,
                    expose: None,
                },
            },
        })
        .await;

        // Even without calling Refresh first (stale inventory says unloaded),
        // DeleteJoshuaModel queries live /status and refuses with Conflict.
        let reply = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::DeleteJoshuaModel {
                    instance_id: id,
                    path: file_name,
                },
            })
            .await
            .body;
        assert!(
            matches!(reply, Reply::Error(ref r) if r.kind == ErrorKind::Conflict),
            "expected Conflict for live-loaded model, got {reply:?}"
        );
        assert!(file_path.is_file(), "loaded GGUF must not be deleted");
    }

    #[tokio::test]
    async fn refresh_stale_catalogs_renews_catalogs_within_lead_window_before_expiry() {
        let root = tempfile::tempdir().unwrap();
        let g = Gateway::open(root.path()).unwrap();
        let provider_id = Id::new_v4();
        let now_ts = provider::now();
        {
            let mut store = g.lock().unwrap();
            store.state.settings.providers.push(ProviderConfig {
                id: provider_id,
                label: "Local".into(),
                base_url: "http://127.0.0.1:1/v1".into(),
                credential: None,
                api: Default::default(),
                shared: false,
            });
            store.state.catalogs.push(Catalog {
                provider: provider_id,
                source: "http://127.0.0.1:1/v1/models".into(),
                fetched_at: now_ts,
                expires_at: now_ts + REFRESH_LEAD + 60,
                models: vec![],
                balance: None,
                balance_currency: None,
                token_balance: None,
            });
        }

        // Outside the lead window: no refresh attempted.
        g.refresh_stale_catalogs().await.unwrap();
        assert!(
            !g.refreshed.lock().unwrap().contains_key(&provider_id),
            "fresh catalog outside REFRESH_LEAD should not be refreshed"
        );

        // Inside the lead window (not yet expired, but within REFRESH_LEAD):
        // background refresh attempts renewal proactively before expiry.
        {
            let mut store = g.lock().unwrap();
            store.state.catalogs[0].expires_at = now_ts + REFRESH_LEAD.saturating_sub(10);
        }
        g.refresh_stale_catalogs().await.unwrap();
        assert!(
            g.refreshed.lock().unwrap().contains_key(&provider_id),
            "catalog within REFRESH_LEAD must be refreshed proactively before expiry"
        );
    }

    #[tokio::test]
    async fn new_projects_make_their_folder_only_when_asked_and_never_in_state() {
        let root = tempfile::tempdir().unwrap();
        let parent = tempfile::tempdir().unwrap();
        let g = Gateway::open(root.path()).unwrap();
        let ask = |root: &std::path::Path, create: bool| Request {
            id: Id::new_v4(),
            body: Command::CreateProject {
                name: "Fresh".into(),
                root: root.to_owned(),
                create,
            },
        };
        let wanted = parent.path().join("fresh/app");
        let missing = g.request(ask(&wanted, false)).await.body;
        let Reply::Error(report) = missing else {
            panic!("a missing folder needs create: {missing:?}");
        };
        assert_eq!(report.kind, ErrorKind::NotFound);
        assert!(!wanted.exists());
        let Reply::Project(project) = g.request(ask(&wanted, true)).await.body else {
            panic!("expected Project");
        };
        assert!(wanted.is_dir());
        assert_eq!(
            project.root,
            std::fs::canonicalize(&wanted).unwrap().to_string_lossy()
        );
        // Its coordinator reads the web from the start (D-24); the project
        // itself stays the user's to grant.
        assert_eq!(
            g.snapshot()
                .unwrap()
                .thread(project.manager)
                .unwrap()
                .grant
                .capabilities,
            [Capability::Web].into()
        );
        let inside = root.path().join("projects/sneaky");
        let refused = g.request(ask(&inside, true)).await.body;
        let Reply::Error(report) = refused else {
            panic!("a workspace inside gateway state must be refused: {refused:?}");
        };
        assert_eq!(report.kind, ErrorKind::PermissionDenied);
        assert!(!inside.exists());
        // The picker lists what is there and makes folders on request.
        let parent_path = parent.path().to_owned();
        let Reply::Folders(listing) = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::CreateFolder {
                    parent: parent_path.clone(),
                    name: "other".into(),
                },
            })
            .await
            .body
        else {
            panic!("expected Folders");
        };
        assert!(listing.path.ends_with("other"));
        let Reply::Folders(listing) = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::ListFolders {
                    path: Some(parent_path),
                },
            })
            .await
            .body
        else {
            panic!("expected Folders");
        };
        let names: Vec<_> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["fresh", "other"]);
    }

    #[tokio::test]
    async fn create_thread_applies_mode_defaults_budget_model_and_sole_project() {
        let root = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let g = Gateway::open(root.path()).unwrap();

        // Create a single project so CreateThread auto-attaches it.
        let Reply::Project(project) = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::CreateProject {
                    name: "Solo".into(),
                    root: workspace.path().to_path_buf(),
                    create: false,
                },
            })
            .await
            .body
        else {
            panic!("expected Project");
        };

        // Add a provider + fresh catalog with a runtime-generated model id and set it as default.
        let provider_id = Id::new_v4();
        let model_id = format!("m-{}", Id::new_v4().simple());
        let key = ModelKey {
            provider: provider_id,
            model: model_id.clone(),
        };
        {
            let mut store = g.lock().unwrap();
            store.state.settings.providers.push(ProviderConfig {
                id: provider_id,
                label: "Local".into(),
                base_url: "http://127.0.0.1:18331/v1".into(),
                credential: None,
                api: Default::default(),
                shared: false,
            });
            let now = now();
            store.state.catalogs.push(Catalog {
                provider: provider_id,
                source: "http://127.0.0.1:18331/v1/models".into(),
                fetched_at: now,
                expires_at: now + 3600,
                models: vec![ModelInfo {
                    key: key.clone(),
                    name: model_id,
                    context_limit: Some(8192),
                    output_limit: None,
                    input_cost_per_token: None,
                    output_cost_per_token: None,
                    reasoning: None,
                    reasoning_efforts: vec![],
                    reasoning_object: false,
                    image_input: None,
                }],
                balance: None,
                balance_currency: None,
                token_balance: None,
            });
            store.state.settings.default_model = Some(key.clone());
            store.state.settings.default_tool_budget = ToolBudget {
                rounds: 12,
                tool_calls: 40,
                tokens: None,
            };
        }

        let Reply::Thread(thread) = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::CreateThread {
                    title: "Defaulted".into(),
                    mode: Mode::Research,
                },
            })
            .await
            .body
        else {
            panic!("expected Thread");
        };

        assert_eq!(
            thread.grant.capabilities,
            [
                Capability::ReadHarness,
                Capability::Network,
                Capability::Web
            ]
            .into_iter()
            .collect()
        );
        assert_eq!(thread.tool_budget.rounds, 12);
        assert_eq!(thread.tool_budget.tool_calls, 40);
        assert_eq!(thread.model.as_ref(), Some(&key));
        assert!(thread.grant.models.contains(&key));
        assert_eq!(thread.project, None);
        let _ = project;
    }

    #[tokio::test]
    async fn new_chat_switched_to_code_allows_backend_grant_edits_and_retains_read_harness() {
        let root = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let g = Gateway::open(root.path()).unwrap();

        let Reply::Project(project) = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::CreateProject {
                    name: "Solo".into(),
                    root: workspace.path().to_path_buf(),
                    create: false,
                },
            })
            .await
            .body
        else {
            panic!("expected Project");
        };

        let Reply::Thread(chat) = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::CreateThread {
                    title: "Chat".into(),
                    mode: Mode::Chat,
                },
            })
            .await
            .body
        else {
            panic!("expected Thread");
        };
        assert!(chat.grant.capabilities.contains(&Capability::ReadHarness));
        {
            let mut store = g.lock().unwrap();
            store.thread_mut(chat.id).unwrap().project = Some(project.id);
        }

        // Switch mode to Code (retains ReadHarness).
        let Reply::Thread(code) = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::ConfigureThread {
                    id: chat.id,
                    mode: Mode::Code,
                    model: None,
                    subagent_models: BTreeSet::new(),
                },
            })
            .await
            .body
        else {
            panic!("expected Thread");
        };
        assert!(code.grant.capabilities.contains(&Capability::ReadHarness));

        // Granting ReadWorkspace via SetBackend (editable set only) succeeds
        // and preserves ReadHarness server-side.
        let reply = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::SetBackend {
                    thread: chat.id,
                    backend: CodingBackend::Native,
                    capabilities: [Capability::ReadWorkspace].into_iter().collect(),
                },
            })
            .await
            .body;
        assert_eq!(reply, Reply::Ok);

        let snap = g.snapshot().unwrap();
        let updated = snap.thread(chat.id).unwrap();
        assert!(
            updated
                .grant
                .capabilities
                .contains(&Capability::ReadWorkspace)
        );
        assert!(
            updated
                .grant
                .capabilities
                .contains(&Capability::ReadHarness)
        );
    }

    #[tokio::test]
    async fn save_settings_rejects_write_default_without_read() {
        let root = tempfile::tempdir().unwrap();
        let g = Gateway::open(root.path()).unwrap();

        let mut settings = g.snapshot().unwrap().settings;
        if let Some(code) = settings.prompts.iter_mut().find(|p| p.mode == Mode::Code) {
            code.default_capabilities = Some([Capability::WriteWorkspace].into_iter().collect());
        }
        let reply = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::SaveSettings(Box::new(settings)),
            })
            .await
            .body;
        assert!(
            matches!(reply, Reply::Error(ref e) if e.kind == ErrorKind::InvalidRequest),
            "expected InvalidRequest error for WriteWorkspace without ReadWorkspace, got {reply:?}"
        );

        let mut settings = g.snapshot().unwrap().settings;
        if let Some(code) = settings.prompts.iter_mut().find(|p| p.mode == Mode::Code) {
            code.default_capabilities = Some([Capability::GitWrite].into_iter().collect());
        }
        let reply = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::SaveSettings(Box::new(settings)),
            })
            .await
            .body;
        assert!(
            matches!(reply, Reply::Error(ref e) if e.kind == ErrorKind::InvalidRequest),
            "expected InvalidRequest error for GitWrite without GitRead, got {reply:?}"
        );
    }

    #[tokio::test]
    async fn create_thread_falls_back_past_invalid_default_and_picks_last_used_model_by_recency() {
        let root = tempfile::tempdir().unwrap();
        let g = Gateway::open(root.path()).unwrap();

        let provider_id = Id::new_v4();
        let gone_key = ModelKey {
            provider: provider_id,
            model: format!("gone-{}", Id::new_v4().simple()),
        };
        let key_a = ModelKey {
            provider: provider_id,
            model: format!("a-{}", Id::new_v4().simple()),
        };
        let key_b = ModelKey {
            provider: provider_id,
            model: format!("b-{}", Id::new_v4().simple()),
        };
        {
            let mut store = g.lock().unwrap();
            store.state.settings.providers.push(ProviderConfig {
                id: provider_id,
                label: "Local".into(),
                base_url: "http://127.0.0.1:18332/v1".into(),
                credential: None,
                api: Default::default(),
                shared: false,
            });
            let ts = now();
            store.state.catalogs.push(Catalog {
                provider: provider_id,
                source: "http://127.0.0.1:18332/v1/models".into(),
                fetched_at: ts,
                expires_at: ts + 3600,
                models: vec![
                    ModelInfo {
                        key: key_a.clone(),
                        name: key_a.model.clone(),
                        context_limit: Some(8192),
                        output_limit: None,
                        input_cost_per_token: None,
                        output_cost_per_token: None,
                        reasoning: None,
                        reasoning_efforts: vec![],
                        reasoning_object: false,
                        image_input: None,
                    },
                    ModelInfo {
                        key: key_b.clone(),
                        name: key_b.model.clone(),
                        context_limit: Some(8192),
                        output_limit: None,
                        input_cost_per_token: None,
                        output_cost_per_token: None,
                        reasoning: None,
                        reasoning_efforts: vec![],
                        reasoning_object: false,
                        image_input: None,
                    },
                ],
                balance: None,
                balance_currency: None,
                token_balance: None,
            });
            // Configured default is gone from the catalog.
            store.state.settings.default_model = Some(gone_key.clone());

            // Older thread T1 has key_b and a newer message timestamp (at = 200).
            let mut t1 = Thread::new("T1".into(), Mode::Chat);
            t1.model = Some(key_b.clone());
            t1.messages.push(Message::new(
                Role::User,
                "recent".into(),
                200,
                CodingBackend::Native,
            ));
            store.state.threads.push(t1);

            // Newer thread T2 has key_a and an older message timestamp (at = 100).
            let mut t2 = Thread::new("T2".into(), Mode::Chat);
            t2.model = Some(key_a.clone());
            t2.messages.push(Message::new(
                Role::User,
                "older".into(),
                100,
                CodingBackend::Native,
            ));
            store.state.threads.push(t2);

            // Newest thread T3 has a removed model (even with at = 300) and must be skipped.
            let mut t3 = Thread::new("T3".into(), Mode::Chat);
            t3.model = Some(gone_key);
            t3.messages.push(Message::new(
                Role::User,
                "stale".into(),
                300,
                CodingBackend::Native,
            ));
            store.state.threads.push(t3);
        }

        let Reply::Thread(created) = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::CreateThread {
                    title: "Auto".into(),
                    mode: Mode::Chat,
                },
            })
            .await
            .body
        else {
            panic!("expected Thread");
        };
        assert_eq!(
            created.model.as_ref(),
            Some(&key_b),
            "should fall back past invalid default & T3 and select T1's most-recently-used model"
        );
    }

    #[tokio::test]
    async fn save_joshua_instance_registers_provider_immediately_when_enabled() {
        let root = tempfile::tempdir().unwrap();
        let g = Gateway::open(root.path()).unwrap();

        // Saving with auto_register_provider = false does not create a provider.
        let id = Id::new_v4();
        let mut cfg = JoshuaInstanceConfig {
            id,
            name: "Local Joshua".into(),
            host: JoshuaHost::Local,
            embedded: false,
            local_port: 18440,
            models_dir: "~/models".into(),
            options: Default::default(),
            credential: Some("joshua-token".into()),
            auto_register_provider: false,
            build_backends: None,
            expose: None,
        };
        let Reply::JoshuaInstance(saved) = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::SaveJoshuaInstance {
                    config: cfg.clone(),
                },
            })
            .await
            .body
        else {
            panic!("expected JoshuaInstance");
        };
        assert_eq!(saved.provider_id, None);
        assert!(g.snapshot().unwrap().settings.providers.is_empty());

        // Enabling auto_register_provider on save immediately creates the linked provider.
        cfg.auto_register_provider = true;
        let Reply::JoshuaInstance(updated) = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::SaveJoshuaInstance { config: cfg },
            })
            .await
            .body
        else {
            panic!("expected JoshuaInstance");
        };
        let provider_id = updated
            .provider_id
            .expect("provider_id should be populated immediately on save");
        let snap = g.snapshot().unwrap();
        let provider = snap
            .settings
            .providers
            .iter()
            .find(|p| p.id == provider_id)
            .expect("linked provider should exist in settings.providers");
        assert_eq!(provider.label, "Local Joshua");
        assert_eq!(provider.base_url, "http://127.0.0.1:18440/v1");
        assert_eq!(provider.credential.as_deref(), Some("joshua-token"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_embedded_joshua_instance_runs_in_this_process_and_stops_cleanly() {
        let root = tempfile::tempdir().unwrap();
        let models_dir = root.path().join("models");
        let port = {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            listener.local_addr().unwrap().port()
        };
        let g = Gateway::open(root.path()).unwrap();
        let id = Id::new_v4();
        let cfg = JoshuaInstanceConfig {
            id,
            name: "Embedded Joshua".into(),
            host: JoshuaHost::Local,
            embedded: true,
            local_port: port,
            models_dir: models_dir.to_string_lossy().into_owned(),
            options: JoshuaServeOptions::default(),
            credential: None,
            auto_register_provider: true,
            build_backends: None,
            expose: None,
        };
        let Reply::JoshuaInstance(saved) = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::SaveJoshuaInstance { config: cfg },
            })
            .await
            .body
        else {
            panic!("expected JoshuaInstance");
        };
        let provider_id = saved.provider_id.expect("auto-registered provider id");

        // Start runs the engine and Joshua's router in this gateway process,
        // answering on the instance's loopback port.
        let Reply::JoshuaInstance(started) = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::StartJoshuaInstance { id },
            })
            .await
            .body
        else {
            panic!("expected started JoshuaInstance");
        };
        assert!(
            started.run_state.is_managed_running(),
            "embedded instance should be managed running, got {:?}",
            started.run_state
        );
        assert!(
            matches!(
                started.run_state,
                JoshuaRunState::Running { pid: Some(pid), .. } if pid == std::process::id()
            ),
            "an embedded server belongs to the gateway's own process: {:?}",
            started.run_state
        );
        assert_eq!(started.provider_id, Some(provider_id));
        // Embedded Joshua dispatches strictly in-process without binding a
        // loopback TCP port, so the configured port remains free for other uses.
        let unbound = tokio::net::TcpListener::bind(("127.0.0.1", port)).await;
        assert!(
            unbound.is_ok(),
            "embedded Joshua should not bind an unauthenticated loopback TCP port: {unbound:?}"
        );
        drop(unbound);

        // Catalog refresh routes directly into the in-process Joshua router.
        let Reply::Catalog(catalog) = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::RefreshCatalog {
                    provider: provider_id,
                },
            })
            .await
            .body
        else {
            panic!("expected Catalog reply from in-process embedded Joshua");
        };
        assert_eq!(catalog.provider, provider_id);
        assert!(catalog.models.is_empty());

        // The engine is compiled into this build: installing a binary is refused.
        let install = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::InstallJoshua { id, update: true },
            })
            .await
            .body;
        assert!(
            matches!(install, Reply::Error(ref r) if r.kind == ErrorKind::InvalidRequest),
            "an embedded instance has no binary to install: {install:?}"
        );

        // Stop shuts the embedded server down and releases its port.
        let Reply::JoshuaInstance(stopped) = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::StopJoshuaInstance { id },
            })
            .await
            .body
        else {
            panic!("expected stopped JoshuaInstance");
        };
        assert!(
            !stopped.run_state.is_running(),
            "embedded instance should stop, got {:?}",
            stopped.run_state
        );
        // Once stopped, refreshing the embedded provider reports the engine as
        // unavailable without falling back to TCP on `local_port`.
        let stopped_refresh = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::RefreshCatalog {
                    provider: provider_id,
                },
            })
            .await
            .body;
        assert!(
            matches!(
                stopped_refresh,
                Reply::Error(ref report)
                    if report.kind == ErrorKind::Unavailable
                        && report.message.contains("embedded Joshua")
            ),
            "stopped embedded provider should not fall back to TCP: {stopped_refresh:?}"
        );
        let rebound = std::net::TcpListener::bind(("127.0.0.1", port));
        assert!(rebound.is_ok(), "the port was not released: {rebound:?}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_exposed_embedded_joshua_checks_outside_keys_and_closes_with_the_instance() {
        let root = tempfile::tempdir().unwrap();
        let free = || {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let (port, outside) = (free(), free());
        let g = Gateway::open(root.path()).unwrap();
        let id = Id::new_v4();
        let mut cfg = JoshuaInstanceConfig {
            id,
            name: "Exposed Joshua".into(),
            host: JoshuaHost::Local,
            embedded: true,
            local_port: port,
            models_dir: root.path().join("models").to_string_lossy().into_owned(),
            options: JoshuaServeOptions::default(),
            credential: None,
            auto_register_provider: false,
            build_backends: None,
            expose: Some(JoshuaExposure {
                listen: format!("0.0.0.0:{outside}"),
                apis: JoshuaApi::COMPATIBLE.to_vec(),
                credential: "outside-tools".into(),
                tls: JoshuaExposureTls::Off,
                names: Vec::new(),
            }),
        };
        let save = |cfg: JoshuaInstanceConfig| {
            g.request(Request {
                id: Id::new_v4(),
                body: Command::SaveJoshuaInstance { config: cfg },
            })
        };
        // Plain HTTP is for loopback only, and only an embedded instance
        // has a router to serve.
        let refused = save(cfg.clone()).await.body;
        assert!(
            matches!(refused, Reply::Error(ref r) if r.kind == ErrorKind::InvalidRequest),
            "{refused:?}"
        );
        let mut external = cfg.clone();
        external.embedded = false;
        if let Some(expose) = &mut external.expose {
            expose.listen = format!("127.0.0.1:{outside}");
        }
        let refused = save(external).await.body;
        assert!(
            matches!(refused, Reply::Error(ref r) if r.kind == ErrorKind::InvalidRequest),
            "{refused:?}"
        );
        if let Some(expose) = &mut cfg.expose {
            expose.listen = format!("127.0.0.1:{outside}");
        }
        assert!(matches!(save(cfg).await.body, Reply::JoshuaInstance(_)));

        let Reply::JoshuaInstance(started) = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::StartJoshuaInstance { id },
            })
            .await
            .body
        else {
            panic!("expected started JoshuaInstance");
        };
        let base = format!("http://127.0.0.1:{outside}");
        assert_eq!(
            started.exposed,
            Some(JoshuaExposed {
                url: base.clone(),
                fingerprint: None
            })
        );
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .unwrap();
        let status = |key: Option<&'static str>| {
            let request = http.get(format!("{base}/v1/models"));
            let request = match key {
                Some(key) => request.bearer_auth(key),
                None => request,
            };
            async move { request.send().await.unwrap().status().as_u16() }
        };
        assert_eq!(status(None).await, 401);
        // No vault broker answers here, so no key can be checked: the
        // request is turned away for now rather than let through.
        assert_eq!(status(Some("anything")).await, 503);

        // The client keeps its connection for reuse, so the restart closes
        // it from the server side; the outside port must open again at once.
        let Reply::JoshuaInstance(restarted) = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::RestartJoshuaInstance { id },
            })
            .await
            .body
        else {
            panic!("expected restarted JoshuaInstance");
        };
        assert_eq!(restarted.exposed, started.exposed);
        assert_eq!(status(None).await, 401);

        let Reply::JoshuaInstance(stopped) = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::StopJoshuaInstance { id },
            })
            .await
            .body
        else {
            panic!("expected stopped JoshuaInstance");
        };
        assert_eq!(stopped.exposed, None);
        let rebound = std::net::TcpListener::bind(("127.0.0.1", outside));
        assert!(
            rebound.is_ok(),
            "the outside port was not released: {rebound:?}"
        );
    }

    #[tokio::test]
    async fn a_save_without_a_flag_list_keeps_the_stored_flags() {
        let root = tempfile::tempdir().unwrap();
        let g = Gateway::open(root.path()).unwrap();
        let id = Id::new_v4();
        let config = |flags: Option<Vec<JoshuaFlag>>| JoshuaInstanceConfig {
            id,
            name: "Workstation".into(),
            host: JoshuaHost::Local,
            embedded: false,
            local_port: 18471,
            models_dir: root.path().join("models").to_string_lossy().into_owned(),
            options: JoshuaServeOptions {
                flags,
                ..Default::default()
            },
            credential: None,
            auto_register_provider: false,
            build_backends: None,
            expose: None,
        };
        let save = |config: JoshuaInstanceConfig| async {
            match g
                .request(Request {
                    id: Id::new_v4(),
                    body: Command::SaveJoshuaInstance { config },
                })
                .await
                .body
            {
                Reply::JoshuaInstance(saved) => saved.config.options.flags,
                other => panic!("expected JoshuaInstance, got {other:?}"),
            }
        };
        let temp = vec![JoshuaFlag {
            name: "temp".into(),
            values: vec!["0.5".into()],
        }];
        assert_eq!(save(config(Some(temp.clone()))).await, Some(temp.clone()));
        // A client from before the option list renames it: the flags stay.
        assert_eq!(save(config(None)).await, Some(temp));
        // The current editor clears them with an empty list.
        assert_eq!(save(config(Some(Vec::new()))).await, Some(Vec::new()));

        // Kept flags are checked against the host the instance moves to: a
        // multi-line template cannot go to an SSH host, so an older client
        // moving the instance there is refused and nothing changes.
        let template = vec![JoshuaFlag {
            name: "chat-template".into(),
            values: vec!["{{ a }}\n{{ b }}".into()],
        }];
        assert_eq!(
            save(config(Some(template.clone()))).await,
            Some(template.clone())
        );
        let mut moved = config(None);
        moved.host = JoshuaHost::Ssh {
            endpoint: "me@gpu-box".into(),
            remote_port: 18472,
        };
        let refused = g
            .request(Request {
                id: Id::new_v4(),
                body: Command::SaveJoshuaInstance { config: moved },
            })
            .await
            .body;
        assert!(
            matches!(refused, Reply::Error(ref r) if r.kind == ErrorKind::InvalidRequest),
            "{refused:?}"
        );
        let stored = g.lock().unwrap().state.joshua_instance(id).unwrap().clone();
        assert_eq!(stored.config.host, JoshuaHost::Local);
        assert_eq!(stored.config.options.flags, Some(template));
    }

    #[tokio::test]
    async fn embedded_joshua_refuses_a_remote_host_a_token_and_workers() {
        let root = tempfile::tempdir().unwrap();
        let g = Gateway::open(root.path()).unwrap();
        let base = |port| JoshuaInstanceConfig {
            id: Id::new_v4(),
            name: "Embedded Joshua".into(),
            host: JoshuaHost::Local,
            embedded: true,
            local_port: port,
            models_dir: root.path().join("models").to_string_lossy().into_owned(),
            options: JoshuaServeOptions::default(),
            credential: None,
            auto_register_provider: false,
            build_backends: None,
            expose: None,
        };
        let save = async |cfg: JoshuaInstanceConfig| {
            g.request(Request {
                id: Id::new_v4(),
                body: Command::SaveJoshuaInstance { config: cfg },
            })
            .await
            .body
        };
        let refused = |reply: Reply, what: &str| {
            assert!(
                matches!(reply, Reply::Error(ref r) if r.kind == ErrorKind::InvalidRequest),
                "{what} must be refused as InvalidRequest, got {reply:?}"
            );
        };

        let mut ssh = base(18551);
        ssh.host = JoshuaHost::Ssh {
            endpoint: "ssh://user@gpu-box.example".into(),
            remote_port: 8331,
        };
        refused(save(ssh).await, "an embedded SSH instance");

        let mut token = base(18552);
        token.credential = Some("joshua-token".into());
        refused(
            save(token).await,
            "an embedded instance with a vault credential",
        );

        let mut workers = base(18553);
        workers.options.workers = vec!["10.0.0.2:9000".into()];
        refused(
            save(workers).await,
            "an embedded instance with distributed workers",
        );

        assert_eq!(g.snapshot().unwrap().joshua_instances.len(), 0);
    }

    #[test]
    fn fail_run_records_backend_path_failure_only_for_installation_paths() {
        let make_thread = || {
            let mut thread = Thread::new("ACP test".into(), Mode::Chat);
            thread.backend = CodingBackend::Acp;
            thread.acp_agent = Some("antigravity".into());
            thread
        };

        for what in [
            crate::backends::MissingPath::InstallDir,
            crate::backends::MissingPath::Executable,
            crate::backends::MissingPath::AdapterScript,
        ] {
            let direct = crate::backends::BackendError::Missing {
                what,
                path: PathBuf::from("/opt/missing/target"),
                source: std::io::Error::from(std::io::ErrorKind::NotFound),
            };
            let mut thread = make_thread();
            fail_run(&mut thread, Id::new_v4(), &direct);
            assert_eq!(
                thread.backend_path_failure,
                Some(a206_core::BackendPathFailure {
                    backend: CodingBackend::Acp,
                    acp_agent: Some("antigravity".into()),
                }),
                "{what} (direct) must record backend_path_failure"
            );

            let wrapped = GatewayError::Backend(direct);
            let mut thread = make_thread();
            fail_run(&mut thread, Id::new_v4(), &wrapped);
            assert_eq!(
                thread.backend_path_failure,
                Some(a206_core::BackendPathFailure {
                    backend: CodingBackend::Acp,
                    acp_agent: Some("antigravity".into()),
                }),
                "{what} (wrapped in GatewayError) must record backend_path_failure"
            );
        }

        for what in [
            crate::backends::MissingPath::ProjectDir,
            crate::backends::MissingPath::ApplicationState,
        ] {
            let mut thread = make_thread();
            let err = GatewayError::Backend(crate::backends::BackendError::Missing {
                what,
                path: PathBuf::from("/opt/moved-project"),
                source: std::io::Error::from(std::io::ErrorKind::NotFound),
            });
            fail_run(&mut thread, Id::new_v4(), &err);
            assert_eq!(
                thread.backend_path_failure, None,
                "{what} must NOT record backend_path_failure"
            );
        }
    }
}
