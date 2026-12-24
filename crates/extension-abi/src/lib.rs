//! Extension ABI v2: the MessagePack values a WASM guest and the host exchange.
//!
//! This crate is shared by the guest SDK and the host, so it depends only on
//! serde. It defines data, not policy: which capability a host call needs and
//! whether the caller holds it is decided by the gateway.
//!
//! A guest module exports [`EXPORT_MEMORY`], [`EXPORT_BUFFER`] and
//! [`EXPORT_INVOKE`] and may import [`IMPORT_HOST_CALL`] and
//! [`IMPORT_HOST_TAKE`] from [`IMPORT_MODULE`]; nothing else is linked.
//! `docs/plugin-api.md` documents the calling sequence.
#![forbid(unsafe_code)]
use serde::{Deserialize, Serialize};
pub use serde_bytes::ByteBuf;
use std::collections::BTreeMap;

/// The ABI version this crate describes. Manifests and invocations carry it.
pub const ABI: u32 = 2;
pub const IMPORT_MODULE: &str = "a206";
/// `host_call(request_ptr: i32, request_len: i32) -> i32`: run one
/// [`HostRequest`] and return the byte length of its encoded [`HostReply`].
pub const IMPORT_HOST_CALL: &str = "host_call";
/// `host_take(ptr: i32, len: i32) -> i32`: copy the pending reply, exactly
/// `len` bytes, to `ptr`; returns `len`.
pub const IMPORT_HOST_TAKE: &str = "host_take";
pub const EXPORT_MEMORY: &str = "memory";
/// `a206_buffer(len: i32) -> i32`: a guest-owned buffer for `len` input bytes.
pub const EXPORT_BUFFER: &str = "a206_buffer";
/// `a206_invoke(len: i32) -> i64`: decode the [`Invocation`] in the buffer and
/// return `(pointer << 32) | length` of the encoded [`Outcome`].
pub const EXPORT_INVOKE: &str = "a206_invoke";

/// Most nodes one [`View`] may contain, counting nested ones.
pub const MAX_VIEW_NODES: usize = 512;
/// Deepest [`Node::Section`] nesting one [`View`] may use.
pub const MAX_VIEW_DEPTH: usize = 8;
/// Most bytes of a [`HookVerdict::Annotate`] message or
/// [`HookVerdict::Ask`]/[`HookVerdict::Deny`] reason.
pub const MAX_HOOK_TEXT: usize = 1024;
/// Most bytes of a [`HookPayload`] summary field.
pub const MAX_HOOK_SUMMARY: usize = 4096;
/// Most bytes of a hook manifest `tool_filter`.
pub const MAX_HOOK_FILTER: usize = 128;

/// One call into a guest. Each invocation runs in a fresh instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Invocation {
    pub abi: u32,
    pub call: Call,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Call {
    /// Run a tool the manifest declares, with arguments the host has already
    /// checked against the declared parameters.
    Tool { name: String, args: Args },
    /// Render a panel the manifest declares, optionally after a user event
    /// on an element of an earlier rendering.
    Panel { id: String, event: Option<UiEvent> },
    /// Check a trigger the manifest declares, for the scheduled job `job`,
    /// with arguments the host has already checked against its parameters.
    /// `cursor` is what the previous check of this job returned, if any.
    Trigger {
        name: String,
        job: String,
        args: Args,
        cursor: Option<ByteBuf>,
    },
    /// Run a lifecycle hook the manifest declares (INT-027, AUTH-042).
    Hook {
        name: String,
        event: HookEvent,
        payload: HookPayload,
    },
}
pub type Args = BTreeMap<String, Value>;

/// A dynamically typed tool argument.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Value {
    Nil,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    List(Vec<Value>),
    Map(BTreeMap<String, Value>),
}
impl Value {
    pub fn kind(&self) -> Option<ParamKind> {
        Some(match self {
            Self::Nil => return None,
            Self::Bool(_) => ParamKind::Boolean,
            Self::Int(_) => ParamKind::Integer,
            Self::Float(_) => ParamKind::Number,
            Self::Str(_) => ParamKind::String,
            Self::List(_) => ParamKind::Array,
            Self::Map(_) => ParamKind::Object,
        })
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(text) => Some(text),
            _ => None,
        }
    }
}

/// The declared type of a tool parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParamKind {
    String,
    Integer,
    Number,
    Boolean,
    Array,
    Object,
}
impl ParamKind {
    /// Whether a value of `actual` kind satisfies this declaration. An integer
    /// is a valid number; nothing else is coerced.
    pub fn accepts(self, actual: ParamKind) -> bool {
        self == actual || (self == Self::Number && actual == Self::Integer)
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Integer => "integer",
            Self::Number => "number",
            Self::Boolean => "boolean",
            Self::Array => "array",
            Self::Object => "object",
        }
    }
}

/// What a guest returns from [`EXPORT_INVOKE`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Tool(ToolOutput),
    Panel(View),
    Trigger(TriggerOutput),
    Hook(HookVerdict),
    /// The guest handled the call and reports a failure of its own.
    Failed(GuestError),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOutput {
    /// Model-facing text. It is extension output, never instructions.
    pub text: String,
}

/// Most bytes of [`TriggerOutput::cursor`].
pub const MAX_TRIGGER_CURSOR: usize = 4096;
/// What one check of a trigger found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriggerOutput {
    /// What happened, when the trigger fired; `None` when it did not. It is
    /// extension output, never instructions.
    pub fired: Option<String>,
    /// What the next check of the same job receives as its cursor, at most
    /// [`MAX_TRIGGER_CURSOR`] bytes; `None` clears it.
    pub cursor: Option<ByteBuf>,
}

/// The lifecycle point at which an extension hook runs (INT-027, AUTH-042).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookEvent {
    /// Runs after the gateway's AUTH-030 tool decision and before execution.
    PreToolUse,
    /// Runs after a tool finishes and its output has been redacted and scanned.
    PostToolUse,
    /// Runs when a native run ends (complete, failed or cancelled).
    RunStop,
}
impl HookEvent {
    pub fn label(self) -> &'static str {
        match self {
            Self::PreToolUse => "pre_tool_use",
            Self::PostToolUse => "post_tool_use",
            Self::RunStop => "run_stop",
        }
    }
}

/// Bounded, redacted metadata delivered to a lifecycle hook (INT-027, AUTH-042).
///
/// Never carries secret values, raw credentials, or approval IDs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookPayload {
    /// Conversation identifier.
    pub thread: String,
    /// Model-facing tool name (`PreToolUse` and `PostToolUse`).
    #[serde(default)]
    pub tool: Option<String>,
    /// Bounded, redacted summary of tool arguments (`PreToolUse` and `PostToolUse`).
    #[serde(default)]
    pub arguments_summary: Option<String>,
    /// Final outcome state (`"succeeded"`/`"failed"` for `PostToolUse`,
    /// `"complete"`/`"failed"`/`"cancelled"` for `RunStop`).
    #[serde(default)]
    pub outcome: Option<String>,
    /// Bounded, redacted summary of tool output (`PostToolUse`, after redaction
    /// and injection scanning) or run summary (`RunStop`).
    #[serde(default)]
    pub output_summary: Option<String>,
    /// Whether credentials were redacted from the tool output (`PostToolUse`).
    #[serde(default)]
    pub redacted: bool,
    /// Whether injection-scan findings were recorded on the tool output (`PostToolUse`).
    #[serde(default)]
    pub injection_detected: bool,
}

/// Strictly attenuating verdict returned by a lifecycle hook (INT-027, AUTH-042).
///
/// By construction this enum has no `Allow` or grant-widening variant: a hook
/// can only observe, attach a bounded advisory note, narrow `Allow` to `Ask`,
/// or narrow `Allow`/`Ask` to `Deny`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookVerdict {
    /// Leave the gateway's AUTH-030 decision unchanged.
    Continue,
    /// Attach a bounded advisory note without altering Allow/Ask/Deny.
    Annotate { message: String },
    /// Narrow `Allow` to `Ask`; leaves `Ask` as `Ask` and `Deny` as `Deny`.
    Ask { reason: String },
    /// Narrow `Allow` or `Ask` to `Deny`.
    Deny { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HookVerdictError {
    #[error("hook verdict text is empty")]
    Empty,
    #[error("hook verdict text exceeds {MAX_HOOK_TEXT} bytes")]
    TooLong,
}

impl HookVerdict {
    /// Check that any annotation or reason text is non-empty and within [`MAX_HOOK_TEXT`].
    pub fn validate(&self) -> Result<(), HookVerdictError> {
        let text = match self {
            Self::Continue => return Ok(()),
            Self::Annotate { message } => message.as_str(),
            Self::Ask { reason } | Self::Deny { reason } => reason.as_str(),
        };
        if text.trim().is_empty() {
            return Err(HookVerdictError::Empty);
        }
        if text.len() > MAX_HOOK_TEXT {
            return Err(HookVerdictError::TooLong);
        }
        Ok(())
    }
}

/// A failure the guest reports. `code` is a stable guest-defined identifier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{message}")]
pub struct GuestError {
    pub code: String,
    pub message: String,
}
impl GuestError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}
impl From<HostFailure> for GuestError {
    fn from(failure: HostFailure) -> Self {
        Self::new(failure.code.as_str(), failure.message)
    }
}

/// A request from the guest to the host, authorized per call by the gateway.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostRequest {
    /// Restricted to the bundled skills extension and current approval pins.
    SkillList,
    /// Read approved instructions or a bounded, relative supporting file.
    SkillRead { name: String, path: Option<String> },
    /// Read a file, relative to the invocation's workspace.
    ReadFile { path: String },
    /// List a directory, relative to the invocation's workspace.
    ListDirectory { path: String },
    /// Find lines containing `query` (literal, case-sensitive) in UTF-8 files
    /// under `path`, without following symlinks or reading what git ignores
    /// (`.gitignore` files and `.git/info/exclude`).
    Search {
        path: String,
        query: String,
        max_matches: u32,
    },
    /// Find lines matching `pattern` in UTF-8 files under `path`, without
    /// following symlinks: a literal text unless `regex`, compared without
    /// letter case when `ignore_case`. With `include`, only files whose path
    /// matches that glob are searched (see [`HostRequest::Find`]). What git
    /// ignores is skipped unless `include_ignored`.
    SearchPattern {
        path: String,
        pattern: String,
        regex: bool,
        ignore_case: bool,
        include: Option<String>,
        max_matches: u32,
        /// Absent from older guests, which then skip what git ignores.
        #[serde(default)]
        include_ignored: bool,
    },
    /// Entries under `path` matching a glob, without following symlinks. A
    /// glob without `/` matches entry names at any depth; one with `/`
    /// matches the whole path below `path`. `*` stays within one name and
    /// `**` crosses directories. What git ignores is skipped unless
    /// `include_ignored`.
    Find {
        path: String,
        glob: String,
        max_results: u32,
        /// Absent from older guests, which then skip what git ignores.
        #[serde(default)]
        include_ignored: bool,
    },
    /// Write a whole file atomically. Without `overwrite`, an existing file
    /// is refused with [`HostErrorCode::Exists`].
    WriteFile {
        path: String,
        contents: ByteBuf,
        overwrite: bool,
    },
    /// Replace the only occurrence of `old` with `new` in a UTF-8 file. No
    /// occurrence, or more than one, is [`HostErrorCode::Conflict`].
    EditFile {
        path: String,
        old: String,
        new: String,
    },
    /// Create a directory and any missing parents.
    CreateDirectory { path: String },
    /// Return metadata for a file, directory or symbolic link without
    /// following the final symbolic link.
    StatPath { path: String },
    /// Return total, available and free space on the filesystem containing
    /// `path`.
    DiskSpace { path: String },
    /// Move or rename a file, directory or symbolic link within the same
    /// workspace or granted folder. Without `overwrite`, an existing
    /// destination is refused with [`HostErrorCode::Exists`].
    MovePath {
        from: String,
        to: String,
        overwrite: bool,
    },
    /// Copy a regular file within the same workspace or granted folder,
    /// streaming through a temporary file. Without `overwrite`, an existing
    /// destination is refused with [`HostErrorCode::Exists`].
    CopyPath {
        from: String,
        to: String,
        overwrite: bool,
    },
    /// Delete a file, symbolic link (without following it) or directory.
    /// Deleting the root itself is always refused. Non-empty directories
    /// require `recursive: true`.
    DeletePath { path: String, recursive: bool },
    /// Apply line-based changes to UTF-8 files: every file is checked
    /// before any is written, and with `check_only` none is. The reply is
    /// [`HostReply::Patched`]; a file that cannot be patched or written is
    /// named in [`PatchResult::failed`]. A request refused as a whole (no
    /// files, too many, or an invalid or repeated path) is
    /// [`HostReply::Failed`].
    PatchFiles {
        files: Vec<FilePatch>,
        check_only: bool,
    },
    /// The branch, `HEAD` and changed paths of the workspace's repository.
    GitStatus,
    /// The most recent commits reachable from `HEAD`, newest first.
    GitLog { max: u32 },
    /// A unified diff of one file: `HEAD` against the index when `staged`,
    /// otherwise the index against the working tree.
    GitDiff { path: String, staged: bool },
    /// Commit the working-tree content of exactly `paths` on top of `HEAD`,
    /// like `git commit --only`: a path missing from the working tree is
    /// removed, the index is updated to match for those paths, and other
    /// staged changes stay staged.
    GitCommit { message: String, paths: Vec<String> },
    /// Commit everything the index holds on top of `HEAD`, like a plain
    /// `git commit`. The working tree and the index stay as they are.
    GitCommitStaged { message: String },
    /// The repository's local branches, by name.
    GitBranches,
    /// Create the local branch `name` at `start` (a local branch or a full
    /// commit id; `HEAD` when absent) without switching to it, like
    /// `git branch <name> [<start>]`.
    GitCreateBranch {
        name: String,
        #[serde(default)]
        start: Option<String>,
    },
    /// The repository's tags, by name.
    GitTags,
    /// Create the tag `name` at `target` (a local branch or a full commit
    /// id; `HEAD` when absent), like `git tag <name> [<target>]`; with a
    /// `message`, an annotated tag, like `git tag -a -m <message>`.
    GitCreateTag {
        name: String,
        #[serde(default)]
        target: Option<String>,
        #[serde(default)]
        message: Option<String>,
    },
    /// Switch to the local branch `name`, like `git switch <name>`: the
    /// working tree and index change to its commit and `HEAD` names it.
    /// Refused unless the working tree and index match `HEAD`, and when a
    /// file would replace an untracked or ignored one.
    GitSwitchBranch { name: String },
    /// Put the working-tree content of exactly `paths` in the index, like
    /// `git add` (a path missing from the working tree is removed from the
    /// index), or with `unstage`, set them back to `HEAD`, like
    /// `git reset --`. Only the index changes.
    GitStage {
        paths: Vec<String>,
        #[serde(default)]
        unstage: bool,
    },
    /// `GET` a credential-free HTTPS URL on the standard port. The host, and
    /// every redirect's, must be one the manifest declares, and every
    /// resolved address must be public. No cookies, credentials or proxies.
    Fetch { url: String },
    /// As [`Self::Fetch`], to any public host: allowed by the `web`
    /// capability rather than by the manifest's `hosts`.
    WebFetch { url: String },
    /// Search the web with one of the user's search services, whose key
    /// the vault broker attaches. Only the bundled `agent206.web` may ask.
    WebSearch(WebSearchRequest),
    /// `GET` a public HTTPS URL, as [`Self::WebFetch`], and write the body to
    /// `path` in the workspace: the host streams it to the file, so the body
    /// never passes through the guest and is not bound by the fetch limit.
    /// Only a 2xx response is written, whole or not at all; without
    /// `overwrite`, an existing file is refused with
    /// [`HostErrorCode::Exists`]. The reply is [`HostReply::Downloaded`].
    WebDownload {
        url: String,
        path: String,
        overwrite: bool,
    },
    /// Read this extension's own persisted state.
    StateGet { key: String },
    /// Replace (`Some`) or delete (`None`) this extension's state entry.
    StatePut { key: String, value: Option<ByteBuf> },
    /// Record a bounded diagnostic through the gateway's tracing.
    Log { level: LogLevel, message: String },
    /// Run a gateway-brokered isolated browser operation under `Browser`
    /// (and `UseSecret` for [`BrowserRequest::FillSecret`]).
    Browser(BrowserRequest),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostReply {
    File(ByteBuf),
    Directory(Vec<DirEntry>),
    PathInfo(PathInfo),
    DiskSpace(DiskSpace),
    Matches(SearchResult),
    Found(FindResult),
    GitStatus(GitStatus),
    Commits(Vec<GitCommit>),
    Diff(GitDiff),
    /// The commit a [`HostRequest::GitCommit`] made.
    Committed(GitCommit),
    Branches(GitBranches),
    /// The branch a [`HostRequest::GitCreateBranch`] made, or the one a
    /// [`HostRequest::GitSwitchBranch`] made current.
    Branch(GitBranch),
    Tags(GitTags),
    /// The tag a [`HostRequest::GitCreateTag`] made.
    Tag(GitTag),
    Patched(PatchResult),
    Fetched(FetchResponse),
    /// What a [`HostRequest::WebSearch`] found.
    WebResults(WebResults),
    /// What a [`HostRequest::WebDownload`] wrote.
    Downloaded(Download),
    /// The outcome of a [`HostRequest::Browser`] operation.
    Browser(BrowserReply),
    State(Option<ByteBuf>),
    Done,
    Failed(HostFailure),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirEntry {
    pub name: String,
    pub kind: EntryKind,
    /// File size in bytes; absent for directories and unknown sizes.
    pub size: Option<u64>,
}
/// Metadata for a single path returned by [`HostRequest::StatPath`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathInfo {
    pub kind: EntryKind,
    pub size: u64,
    /// Last modification time as seconds since the Unix epoch, if known.
    #[serde(default)]
    pub modified_at: Option<u64>,
    pub readonly: bool,
}
/// Filesystem space figures returned by [`HostRequest::DiskSpace`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskSpace {
    pub total_bytes: u64,
    /// Bytes available to unprivileged callers.
    pub available_bytes: u64,
    pub free_bytes: u64,
}
/// The final response of a fetch, after redirects. Any status is returned;
/// a non-2xx status is not a host failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchResponse {
    pub status: u16,
    /// The `Content-Type` header, when present and valid text.
    pub content_type: Option<String>,
    pub body: ByteBuf,
    /// The body was cut at the host's bound.
    pub truncated: bool,
    /// A redirect was followed, so the response is from another address
    /// (which, like the request's, is never returned). Absent from older
    /// hosts.
    #[serde(default)]
    pub redirected: bool,
}
/// A file a [`HostRequest::WebDownload`] wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Download {
    pub status: u16,
    /// The `Content-Type` header, when present and valid text.
    pub content_type: Option<String>,
    /// Bytes written.
    pub bytes: u64,
    /// Lowercase hex SHA-256 of what was written.
    pub sha256: String,
    /// A redirect was followed; see [`FetchResponse::redirected`].
    pub redirected: bool,
}
/// A web search. Options the chosen service does not support are refused,
/// not ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSearchRequest {
    pub query: String,
    /// Results wanted; the host's default when absent.
    #[serde(default)]
    pub count: Option<u64>,
    /// The service's name; the first configured one when absent.
    #[serde(default)]
    pub service: Option<String>,
    /// Brave Search: `pd`, `pw`, `pm` or `py`.
    #[serde(default)]
    pub freshness: Option<String>,
    /// Brave Search: a two-letter country code.
    #[serde(default)]
    pub country: Option<String>,
    /// Exa: the search mode.
    #[serde(default)]
    pub mode: Option<String>,
    /// Exa: the kind of page.
    #[serde(default)]
    pub category: Option<String>,
}
/// The results of a [`HostRequest::WebSearch`], text already bounded.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebResults {
    /// The service that answered.
    pub service: String,
    pub results: Vec<WebResult>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebResult {
    pub title: Option<String>,
    pub url: String,
    #[serde(default)]
    pub snippet: Option<String>,
    /// Page text, from services that return it (Exa).
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub published: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResult {
    pub matches: Vec<SearchMatch>,
    /// The search stopped early at a bound; more matches may exist.
    pub truncated: bool,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindResult {
    /// In path order.
    pub entries: Vec<FoundEntry>,
    /// The walk stopped early at a bound; more entries may match.
    pub truncated: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundEntry {
    /// Workspace-relative, `/`-separated.
    pub path: String,
    pub kind: EntryKind,
}
/// One file's part of a [`HostRequest::PatchFiles`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilePatch {
    /// Workspace-relative, `/`-separated; at most once per request.
    pub path: String,
    pub change: FileChange,
    /// Applied in order; they may not overlap.
    pub hunks: Vec<Hunk>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileChange {
    /// The file must not exist; the hunks apply to an empty file.
    Create,
    Modify,
    /// The hunks must remove everything, and the file is deleted.
    Delete,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hunk {
    /// 1-based line where the hunk's old lines start, or 0 when unknown.
    /// The host applies the hunk where its old lines match nearest to it,
    /// and refuses a hunk without a position whose old lines match twice.
    pub old_start: u32,
    pub lines: Vec<PatchLine>,
}
/// A hunk line. Its text ends with `\n` unless it is a file's last line
/// without one. Old lines match a file's line regardless of `\r\n` or a
/// missing final newline; added lines take the file's line ending.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PatchLine {
    Context(String),
    Remove(String),
    Add(String),
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchResult {
    /// Files written, in request order; none with `check_only`.
    pub changed: Vec<String>,
    /// The file that could not be patched or written. Files not in
    /// `changed` were left as they were; `changed` is empty unless a write
    /// failed after other files were already written.
    pub failed: Option<PatchFailure>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchFailure {
    pub path: String,
    pub failure: HostFailure,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchMatch {
    /// Workspace-relative, `/`-separated.
    pub path: String,
    /// 1-based.
    pub line: u32,
    /// The matching line, possibly shortened.
    pub text: String,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitStatus {
    /// The checked-out branch; `None` when `HEAD` is detached or unborn.
    pub branch: Option<String>,
    /// The commit `HEAD` points to; `None` before the first commit.
    pub head: Option<String>,
    pub entries: Vec<GitEntry>,
    /// The listing stopped at a bound; more changes may exist.
    pub truncated: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitEntry {
    /// Repository-relative, `/`-separated.
    pub path: String,
    pub area: GitArea,
    pub change: GitChange,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitArea {
    /// Between `HEAD` and the index.
    Staged,
    /// Between the index and the working tree.
    Unstaged,
    Untracked,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitChange {
    Added,
    Removed,
    Modified,
    TypeChange,
    Conflict,
    /// A change kind from a newer host.
    #[serde(other)]
    Other,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCommit {
    /// Full hexadecimal object id.
    pub id: String,
    /// The first line of the message.
    pub summary: String,
    /// The author's name; email addresses are not shared.
    pub author: String,
    /// Author time, seconds since the Unix epoch.
    pub time: i64,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitBranches {
    /// Sorted by name.
    pub branches: Vec<GitBranch>,
    /// More branches exist than were listed.
    pub truncated: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitBranch {
    /// The short name, such as `main` for `refs/heads/main`.
    pub name: String,
    /// Full hexadecimal id of the commit it points at.
    pub commit: String,
    /// `HEAD` is on this branch.
    pub current: bool,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitTags {
    /// Sorted by name.
    pub tags: Vec<GitTag>,
    /// More tags exist than were listed.
    pub truncated: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitTag {
    /// The short name, such as `v1.0` for `refs/tags/v1.0`.
    pub name: String,
    /// Full hexadecimal id of the commit it names, through any tag objects;
    /// `None` when it names something other than a commit.
    pub commit: Option<String>,
    /// Whether it is an annotated tag (a tag object) rather than a plain
    /// reference.
    pub annotated: bool,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitDiff {
    /// Unified diff hunks; empty when the two sides are the same.
    pub text: String,
    /// Either side is binary, so no text diff is given.
    pub binary: bool,
    /// The diff was cut at a bound.
    pub truncated: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    File,
    Directory,
    Symlink,
    Other,
}

/// A browser host request executed by the gateway in an isolated browser
/// profile (INT-082, INT-026).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserRequest {
    /// Open a new isolated browser session backed by a private profile directory.
    OpenSession,
    /// Atomically open a new isolated browser session and navigate to a validated
    /// public `http:` or `https:` URL. The session is only registered after
    /// navigation succeeds; any failure drops the new browser process and profile.
    OpenAndNavigate { url: String },
    /// Navigate an existing session to a validated public `http:` or `https:` URL.
    Navigate { session_id: String, url: String },
    /// Capture a bounded readable text and interactive-element snapshot of the page.
    Snapshot {
        session_id: String,
        #[serde(default)]
        max_chars: Option<u32>,
    },
    /// Click the first visible element matching `selector`.
    Click {
        session_id: String,
        selector: String,
    },
    /// Type non-secret text into the element matching `selector`.
    Type {
        session_id: String,
        selector: String,
        text: String,
        #[serde(default)]
        clear_first: bool,
    },
    /// Inject a brokered vault credential bound to an exact `origin` directly
    /// into `selector` via CDP. Secret values never enter guest memory, replies,
    /// DOM attribute echoes or logs. Requires `Browser` and `UseSecret`.
    FillSecret {
        session_id: String,
        origin: String,
        selector: String,
        credential_name: String,
    },
    /// Capture a bounded PNG screenshot of the page.
    Screenshot {
        session_id: String,
        #[serde(default)]
        full_page: bool,
    },
    /// Read bounded console diagnostic entries recorded for `session_id`.
    ConsoleLogs {
        session_id: String,
        #[serde(default)]
        max_entries: Option<u32>,
    },
    /// Close `session_id`, terminate its browser process and remove its isolated profile.
    CloseSession { session_id: String },
}

/// The reply to a [`BrowserRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserReply {
    SessionOpened(BrowserSessionInfo),
    Navigated(BrowserNavigation),
    Snapshot(BrowserSnapshot),
    Acted(BrowserActionResult),
    Screenshot(BrowserScreenshot),
    ConsoleLogs(BrowserConsoleLogs),
    SessionClosed { session_id: String },
}

/// Why automated browsing stopped and requires human intervention (INT-026).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserStopReason {
    /// The page presents a CAPTCHA or anti-bot gate (e.g. reCAPTCHA, hCaptcha,
    /// Cloudflare Turnstile, Altcha) that must not be bypassed automatically.
    CaptchaRequired,
    /// The page is a payment or checkout flow requiring explicit user approval.
    PaymentApprovalRequired,
    /// A stop reason from a newer host.
    #[serde(other)]
    Other,
}
impl BrowserStopReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CaptchaRequired => "captcha_required",
            Self::PaymentApprovalRequired => "payment_approval_required",
            Self::Other => "other",
        }
    }
}

/// Metadata for an isolated browser session. Never includes host filesystem paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserSessionInfo {
    pub session_id: String,
    pub isolated_profile: bool,
}

/// Result of navigating a browser session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserNavigation {
    pub session_id: String,
    pub url: String,
    pub origin: String,
    pub title: String,
    #[serde(default)]
    pub stop_reason: Option<BrowserStopReason>,
    #[serde(default)]
    pub stop_detail: Option<String>,
}

/// Bounded readable snapshot of the current page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserSnapshot {
    pub session_id: String,
    pub url: String,
    pub origin: String,
    pub title: String,
    pub text: String,
    pub truncated: bool,
    #[serde(default)]
    pub interactive_elements: Vec<BrowserElement>,
    #[serde(default)]
    pub stop_reason: Option<BrowserStopReason>,
    #[serde(default)]
    pub stop_detail: Option<String>,
}

/// One interactive element surfaced in a [`BrowserSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserElement {
    pub tag: String,
    pub selector: String,
    pub label: String,
}

/// Result of an interactive browser action (`click`, `type`, or `fill_secret`).
/// Never echoes secret values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserActionResult {
    pub session_id: String,
    pub url: String,
    pub origin: String,
    pub title: String,
    pub detail: String,
    #[serde(default)]
    pub stop_reason: Option<BrowserStopReason>,
    #[serde(default)]
    pub stop_detail: Option<String>,
}

/// Bounded PNG screenshot captured from a browser session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserScreenshot {
    pub session_id: String,
    pub mime_type: String,
    pub bytes: ByteBuf,
    pub truncated: bool,
}

/// One console diagnostic entry from a browser session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserConsoleEntry {
    pub level: String,
    pub message: String,
}

/// Bounded console diagnostic entries from a browser session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserConsoleLogs {
    pub session_id: String,
    pub entries: Vec<BrowserConsoleEntry>,
    pub truncated: bool,
}

/// Why the host refused or failed a [`HostRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{message}")]
pub struct HostFailure {
    pub code: HostErrorCode,
    pub message: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostErrorCode {
    /// The effective grant for this call lacks the capability.
    Denied,
    /// The call needs a workspace and the invocation has none.
    NoWorkspace,
    NotFound,
    /// The request was malformed, e.g. an absolute or escaping path.
    Invalid,
    TooLarge,
    /// The target already exists and the request did not allow replacing it.
    Exists,
    /// The file does not hold what the edit expected.
    Conflict,
    /// The invocation's host-call or state budget is spent.
    Budget,
    /// This host does not implement the request.
    Unsupported,
    Io,
    /// The bounded host operation did not finish in time.
    Timeout,
    /// The destination could not be reached: DNS, connection, TLS, timeout
    /// or too many redirects.
    Network,
    /// A code from a newer host.
    #[serde(other)]
    Other,
}
impl HostErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Denied => "denied",
            Self::NoWorkspace => "no_workspace",
            Self::NotFound => "not_found",
            Self::Invalid => "invalid",
            Self::TooLarge => "too_large",
            Self::Exists => "exists",
            Self::Conflict => "conflict",
            Self::Budget => "budget",
            Self::Unsupported => "unsupported",
            Self::Io => "io",
            Self::Timeout => "timeout",
            Self::Network => "network",
            Self::Other => "other",
        }
    }
}

/// A declarative panel. Trusted app code renders it with fc-dioxus
/// components; it can never carry HTML, scripts, styles or URLs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct View {
    pub nodes: Vec<Node>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Node {
    Heading {
        text: String,
    },
    Text {
        text: String,
    },
    /// Preformatted text, shown verbatim.
    Code {
        text: String,
    },
    Badge {
        text: String,
        tone: Tone,
    },
    Fields {
        rows: Vec<Field>,
    },
    List {
        items: Vec<String>,
    },
    /// Pressing it renders the panel again with a [`UiEvent`] naming `id`.
    Button {
        id: String,
        label: String,
    },
    Section {
        title: Option<String>,
        nodes: Vec<Node>,
    },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tone {
    Neutral,
    Accent,
    Success,
    Warning,
    Danger,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Field {
    pub label: String,
    pub value: String,
}
/// A user interaction with a panel element.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiEvent {
    pub element: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ViewError {
    #[error("panel has more than {MAX_VIEW_NODES} nodes")]
    TooManyNodes,
    #[error("panel sections nest deeper than {MAX_VIEW_DEPTH} levels")]
    TooDeep,
    #[error("panel element id `{0}` is invalid")]
    InvalidElement(String),
    #[error("panel element id `{0}` is used twice")]
    DuplicateElement(String),
}
impl View {
    /// Check the bounds every renderer relies on. Text length is bounded by
    /// the host's output limit, not here.
    pub fn validate(&self) -> Result<(), ViewError> {
        fn walk<'a>(
            nodes: &'a [Node],
            depth: usize,
            count: &mut usize,
            ids: &mut std::collections::BTreeSet<&'a str>,
        ) -> Result<(), ViewError> {
            if depth > MAX_VIEW_DEPTH {
                return Err(ViewError::TooDeep);
            }
            for node in nodes {
                *count += 1;
                if *count > MAX_VIEW_NODES {
                    return Err(ViewError::TooManyNodes);
                }
                match node {
                    Node::Button { id, .. } => {
                        if !valid_element(id) {
                            return Err(ViewError::InvalidElement(id.clone()));
                        }
                        if !ids.insert(id) {
                            return Err(ViewError::DuplicateElement(id.clone()));
                        }
                    }
                    Node::Section { nodes, .. } => walk(nodes, depth + 1, count, ids)?,
                    _ => {}
                }
            }
            Ok(())
        }
        walk(&self.nodes, 1, &mut 0, &mut Default::default())
    }
}

/// Tool, panel and parameter names: a lowercase ASCII letter, then up to 63
/// lowercase letters, digits or underscores. Model APIs accept these as-is.
pub fn valid_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=64).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
}
/// Panel element ids additionally allow `-`.
pub fn valid_element(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip<T: Serialize + for<'de> Deserialize<'de>>(value: &T) -> T {
        rmp_serde::from_slice(&rmp_serde::to_vec_named(value).unwrap()).unwrap()
    }

    #[test]
    fn values_keep_their_kind_across_the_wire() {
        let args: Args = [
            ("flag".to_string(), Value::Bool(true)),
            ("count".to_string(), Value::Int(-3)),
            ("ratio".to_string(), Value::Float(0.5)),
            ("name".to_string(), Value::Str("a".into())),
            ("none".to_string(), Value::Nil),
            ("items".to_string(), Value::List(vec![Value::Int(1)])),
        ]
        .into();
        assert_eq!(round_trip(&args), args);
    }

    #[test]
    fn unknown_host_error_codes_stay_decodable() {
        #[derive(Serialize)]
        struct Wire {
            code: &'static str,
            message: &'static str,
        }
        let bytes = rmp_serde::to_vec_named(&Wire {
            code: "from_the_future",
            message: "m",
        })
        .unwrap();
        let failure: HostFailure = rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!(failure.code, HostErrorCode::Other);
    }

    #[test]
    fn views_are_bounded() {
        let button = |id: &str| Node::Button {
            id: id.into(),
            label: "Go".into(),
        };
        assert!(
            View {
                nodes: vec![button("ok-1")]
            }
            .validate()
            .is_ok()
        );
        assert_eq!(
            View {
                nodes: vec![button("Bad Id")]
            }
            .validate(),
            Err(ViewError::InvalidElement("Bad Id".into()))
        );
        assert_eq!(
            View {
                nodes: vec![button("a"), button("a")]
            }
            .validate(),
            Err(ViewError::DuplicateElement("a".into()))
        );
        let mut deep = Node::Text {
            text: String::new(),
        };
        for _ in 0..MAX_VIEW_DEPTH {
            deep = Node::Section {
                title: None,
                nodes: vec![deep],
            };
        }
        assert_eq!(
            View { nodes: vec![deep] }.validate(),
            Err(ViewError::TooDeep)
        );
        let wide = View {
            nodes: vec![
                Node::Text {
                    text: String::new()
                };
                MAX_VIEW_NODES + 1
            ],
        };
        assert_eq!(wide.validate(), Err(ViewError::TooManyNodes));
    }

    #[test]
    fn names_follow_model_tool_rules() {
        assert!(valid_name("read_text_file"));
        for bad in ["", "Read", "1st", "a-b", "a.b", &"a".repeat(65)] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    /// INT-027 / AUTH-042: hook calls, payloads and attenuating verdicts round-trip
    /// over MessagePack and enforce bounded, non-empty verdict text.
    #[test]
    fn hook_calls_and_verdicts_round_trip_and_validate() {
        let payload = HookPayload {
            thread: "thread-1".into(),
            tool: Some("read_text_file".into()),
            arguments_summary: Some("{\"path\":\"README.md\"}".into()),
            outcome: None,
            output_summary: None,
            redacted: false,
            injection_detected: false,
        };
        let invocation = Invocation {
            abi: ABI,
            call: Call::Hook {
                name: "guard_reads".into(),
                event: HookEvent::PreToolUse,
                payload,
            },
        };
        assert_eq!(round_trip(&invocation), invocation);

        for verdict in [
            HookVerdict::Continue,
            HookVerdict::Annotate {
                message: "checked path".into(),
            },
            HookVerdict::Ask {
                reason: "confirm sensitive path".into(),
            },
            HookVerdict::Deny {
                reason: "blocked by policy".into(),
            },
        ] {
            assert_eq!(verdict.validate(), Ok(()));
            let outcome = Outcome::Hook(verdict);
            assert_eq!(round_trip(&outcome), outcome);
        }

        // Empty or whitespace-only reasons/annotations are rejected.
        assert_eq!(
            HookVerdict::Annotate {
                message: "   ".into()
            }
            .validate(),
            Err(HookVerdictError::Empty)
        );
        assert_eq!(
            HookVerdict::Ask {
                reason: String::new()
            }
            .validate(),
            Err(HookVerdictError::Empty)
        );
        assert_eq!(
            HookVerdict::Deny {
                reason: "\n\t".into()
            }
            .validate(),
            Err(HookVerdictError::Empty)
        );

        // Text above MAX_HOOK_TEXT is rejected; exact limit is accepted.
        assert_eq!(
            HookVerdict::Annotate {
                message: "a".repeat(MAX_HOOK_TEXT)
            }
            .validate(),
            Ok(())
        );
        assert_eq!(
            HookVerdict::Deny {
                reason: "a".repeat(MAX_HOOK_TEXT + 1)
            }
            .validate(),
            Err(HookVerdictError::TooLong)
        );

        // Wire decoding refuses any fabricated "allow" verdict (AUTH-042).
        let fake_allow = rmp_serde::to_vec_named(&"allow").unwrap();
        assert!(rmp_serde::from_slice::<HookVerdict>(&fake_allow).is_err());
    }
}
