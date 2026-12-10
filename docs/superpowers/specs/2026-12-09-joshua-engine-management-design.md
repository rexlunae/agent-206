# Joshua Engine Management Design

Date: 2026-12-09
Status: Proposed
Related spec: `docs/spec/integrations.md` (`INT-110`), `AGENTS.md`

## Goal

Evolve Agent 206's Joshua integration from a single-process, single-model launcher into a full multi-instance, multi-host engine management capability:

1. **Multi-instance & multi-host registry**: Manage any number of named Joshua instances running locally on the gateway host or on remote hosts over verified SSH.
2. **Directory-based multi-model serving**: Launch each instance with `joshua serve --model-dir <dir>` so a single instance serves an entire directory of GGUFs, with live inventory (`GET /v1/models`, `GET /status`) and on-demand `Load` / `Unload` (`POST /v1/models/load`, `POST /v1/models/unload`) without restarting the server.
3. **Model browsing & verified downloading**: Search Hugging Face Hub for GGUF repositories, inspect available quantizations and file sizes (including LFS SHA-256 digests), and download models directly into a target instance's `models_dir` using Agent 206's observable `Download` lifecycle.
4. **Deployment & provider lifecycle**: Detect `joshua` installation and version per host, install or update `joshua` explicitly, start/stop/restart with strict process ownership, and automatically maintain a `ProviderConfig` per running instance with API-discovered models.
5. **First-class `fc-dioxus` UI & CLI parity**: A clean, information-rich engine manager UI (not a port of RustyClaw's minimal UI) backed by shared gateway `Command`s exposed equally to Desktop, Web, TUI, and `agent206 joshua ...` CLI.

---

## Non-Goals & Security Invariants

- **No hardcoded model names, catalogs, limits, capabilities, or prices** (including tests — generate identifiers at runtime).
- **Explicit process ownership**: Never kill, stop, or update a user-managed Joshua server. Each instance distinguishes `Managed` (spawned by Agent 206), `External` (responding on the configured endpoint but not owned by Agent 206), and `Stopped`.
- **No `pkill`, no `sh -c` with untrusted input**: Local commands use argv-safe `tokio::process::Command`; SSH uses `crate::transport::ssh_command` (host verification, keepalives, timeouts) with validated arguments only.
- **Cryptographic integrity**: Local GGUF downloads verify the SHA-256 digest from Hugging Face's LFS metadata (`lfs.oid`) through Agent 206's existing `Download` pipeline. Binary release downloads verify SHA-256 before installation.
- **No `unsafe`, typed `thiserror` + `Classified` errors**: All new runtime/hub errors preserve `source()` and classify cleanly to `ErrorKind`.
- **MIT attribution**: Hugging Face Hub client logic and quantization parsing adapted from RustyClaw carry explicit MIT attribution comments in the owning modules.

---

## Architecture

### 1. Data Model (`crates/core`)

Replace the single `managed_joshua_provider: Option<Id>` slot with a multi-instance model (keeping `#[serde(default)]` for clean upgrades from existing `state.mpk` files):

```rust
/// Where a Joshua instance runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum JoshuaHost {
    Local,
    Ssh {
        /// Validated ssh://user@host[:port] destination.
        endpoint: String,
        /// Port on the remote host where `joshua serve` binds (127.0.0.1:<remote_port>).
        remote_port: u16,
    },
}

/// Optional engine flags passed to `joshua serve`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoshuaServeOptions {
    /// Device backend: "auto", "cpu", "metal", "cuda", "opencl", "vulkan", "sycl".
    pub device: Option<String>,
    /// Context window override (--n-ctx).
    pub n_ctx: Option<u32>,
    /// Tool-call parser override (--tool-call-parser).
    pub tool_call_parser: Option<String>,
    /// Worker addresses (--worker host:port) for distributed placement.
    pub workers: Vec<String>,
}

/// Persisted configuration for one Joshua instance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoshuaInstanceConfig {
    pub id: Id,
    /// Display name (also used as the ProviderConfig label).
    pub name: String,
    pub host: JoshuaHost,
    /// Local loopback port (1025..=65535). For SSH, this is the `-L` forwarded port.
    pub local_port: u16,
    /// Directory containing GGUFs on the target host (default: "~/models").
    pub models_dir: String,
    /// Engine launch parameters.
    #[serde(default)]
    pub options: JoshuaServeOptions,
    /// Automatically register & refresh an OpenAI-compatible ProviderConfig when running.
    #[serde(default = "default_true")]
    pub auto_register_provider: bool,
}

/// Process ownership & reachability state (runtime-only, not persisted as running across restarts).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum JoshuaRunState {
    Stopped,
    Starting,
    Running {
        /// True when spawned & owned by this gateway process; false if an external server answered.
        managed: bool,
        pid: Option<u32>,
        version: Option<String>,
    },
    Error {
        message: String,
    },
}

/// Model entry discovered on an instance (from `GET /v1/models` + `GET /status` + directory scan).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoshuaModelInfo {
    /// Model identifier as reported by Joshua `/v1/models` (or file stem when stopped).
    pub id: String,
    /// Relative path inside `models_dir`, when known.
    pub path: Option<String>,
    /// File size in bytes, when known.
    pub size_bytes: Option<u64>,
    /// Parsed quantization tag (e.g. "Q4_K_M"), if present in filename.
    pub quantization: Option<String>,
    /// Whether the model is currently loaded in memory on the server.
    pub loaded: bool,
    /// Active context length (from `/status` or `/v1/models`).
    pub n_ctx: Option<u32>,
    /// Backend device label reported by `/status` (e.g. "cuda", "metal", "cpu").
    pub backend: Option<String>,
    /// Active in-flight requests reported by `/status`.
    pub in_flight: Option<u32>,
    /// Max concurrency reported by `/status`.
    pub max_concurrency: Option<u32>,
}

/// Live runtime view of a Joshua instance included in `Snapshot`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoshuaInstanceState {
    pub config: JoshuaInstanceConfig,
    pub run_state: JoshuaRunState,
    /// Detected `joshua` binary info on this host (populated on detect/start/install).
    pub installed_version: Option<String>,
    pub binary_path: Option<String>,
    /// Linked `ProviderConfig.id` while registered.
    pub provider_id: Option<Id>,
    /// Latest known model inventory for this instance.
    pub models: Vec<JoshuaModelInfo>,
    /// Active install/update job output tail (bounded, e.g. last 100 lines) and running flag.
    pub deploy_running: bool,
    pub deploy_log: Vec<String>,
}
```

#### Hub Browsing Types (`crates/core`)

```rust
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubModelSummary {
    pub repo_id: String,
    pub downloads: u64,
    pub likes: u64,
    pub tags: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubGgufFile {
    pub path: String,
    pub size_bytes: u64,
    pub quantization: Option<String>,
    /// SHA-256 digest from HF LFS metadata (`lfs.oid`), used to verify downloads.
    pub sha256: Option<String>,
    /// Direct download URL on huggingface.co.
    pub download_url: String,
}
```

#### Snapshot & Events (`crates/core`)

- `Snapshot` adds `#[serde(default)] pub joshua_instances: Vec<JoshuaInstanceState>`.
- On gateway startup (`store.rs`), any persisted `JoshuaInstanceState` resets `run_state` to `Stopped`, `deploy_running = false`, and reconciles stale managed `provider_id` entries (preserving user-configured non-managed providers).
- Existing `managed_joshua_provider: Option<Id>` is retired in favor of checking `joshua_instances.iter().any(|i| i.provider_id == Some(id) && matches!(i.run_state, JoshuaRunState::Running { managed: true, .. }))` so managed providers remain protected from accidental deletion/repointing while running.
- `EventKind::JoshuaChanged(JoshuaInstanceState)` and `EventKind::JoshuaRemoved(Id)` notify clients incrementally.

---

### 2. Gateway Commands (`crates/core` & `crates/runtime`)

All GUI and CLI operations use the same typed `Command` variants:

| Command | Behavior |
|---|---|
| `SaveJoshuaInstance { config: JoshuaInstanceConfig }` | Create or update an instance config (validates unique `local_port`, port `>= 1025`, valid `models_dir`, valid SSH endpoint). Refuses changing host/port while `Running { managed: true }`. |
| `DeleteJoshuaInstance { id: Id }` | Removes a stopped instance config (refuses if managed process is running). |
| `StartJoshuaInstance { id: Id }` | Checks port ownership, launches `joshua serve --model-dir <dir> --addr 127.0.0.1:<port>` (locally or via SSH `-L` tunnel), waits for `GET /v1/models` readiness, fetches `GET /status`, and if `auto_register_provider` is true, creates/updates the instance's `ProviderConfig` and refreshes its model catalog. |
| `StopJoshuaInstance { id: Id }` | Stops only an Agent 206-owned process (`managed: true`). Refuses with a typed `Conflict` error for `External` processes. Cleans up or marks the managed provider offline. |
| `RestartJoshuaInstance { id: Id }` | Stop + Start for a managed instance. |
| `RefreshJoshuaInstance { id: Id }` | Probes `joshua --version` (detect), checks process liveness, queries `GET /v1/models` + `GET /status` (or scans `models_dir` when stopped), and updates `JoshuaInstanceState`. |
| `InstallJoshua { id: Id, update: bool }` | Installs or updates `joshua` on the instance's host (local or SSH). Refuses if a user-managed (`External`) server is detected on that host. Streams progress lines into `deploy_log` and emits `JoshuaChanged`. Uses verified GitHub release archive when available for the target OS/arch, falling back to `cargo install --git https://github.com/rexlunae/joshua joshua --force` (with `update`). |
| `LoadJoshuaModel { instance_id: Id, model: String, n_ctx: Option<u32> }` | Calls `POST /v1/models/load` on the running instance, refreshes `/status` and the linked provider's catalog. |
| `UnloadJoshuaModel { instance_id: Id, model_id: String }` | Calls `POST /v1/models/unload` on the running instance, refreshes `/status`. |
| `DeleteJoshuaModel { instance_id: Id, path: String }` | Validates path stays strictly inside `models_dir` (canonicalized locally; validated relative path remotely), refuses if currently loaded, removes the file, and refreshes inventory. |
| `SearchModelHub { query: String, limit: u16 }` | Queries `https://huggingface.co/api/models?search=<q>&filter=gguf&sort=downloads&direction=-1&limit=<n>` and returns `Reply::HubModels(Vec<HubModelSummary>)`. |
| `ListHubModelFiles { repo_id: String }` | Validates `namespace/name`, queries `https://huggingface.co/api/models/<repo>/tree/main?recursive=true`, filters `.gguf` files, extracts `lfs.oid` (SHA-256) and `size`, parses quantization tags, and returns `Reply::HubFiles(Vec<HubGgufFile>)`. |
| `DownloadHubModel { instance_id: Id, repo_id: String, file_path: String }` | Resolves the file metadata (URL + expected SHA-256) from the Hub: <br>• **Local instance**: dispatches into Agent 206's existing `Download` pipeline targeting `<models_dir>/<sanitized_filename>` with SHA-256 verification and observable `DownloadChanged` events. <br>• **Remote SSH instance**: if Joshua is running, calls Joshua's `POST /api/pull` or streams a verified download into the remote `models_dir` over SSH, tracked as a `Download` record so progress and cancellation work identically in the UI. |

*Note on legacy commands*: Existing `Command::StartJoshua`, `Command::StopJoshua`, `Command::JoshuaStatus` can either be replaced cleanly across the workspace (since `agent-206` owns both client and gateway and `crates/app` is updated in lockstep) or kept as thin shims. Replacing them cleanly keeps `Command` DRY and avoids dead code.

---

### 3. Runtime Implementation (`crates/runtime`)

Split cleanly into focused modules:

1. **`crates/runtime/src/joshua/mod.rs`** — `JoshuaManager` holding `HashMap<Id, ManagedProcess>` (`Child`, `endpoint`, `pid`, `log_path`), process lifecycle (`start`, `stop`, `try_wait`), argv-safe command builders (local & SSH `-L`), local directory scanning (`scan_gguf_models`), and remote SSH operations (`detect`, `list_dir`, `delete_file`, `install_or_update`).
2. **`crates/runtime/src/joshua/client.rs`** — Typed HTTP client for Joshua's server API:
   - `GET /v1/models` → model ids + context limits
   - `GET /status` → version, loaded models (`id`, `n_ctx`, `backend`, `in_flight`, `max_concurrency`, `workers`)
   - `POST /v1/models/load`
   - `POST /v1/models/unload`
   - `POST /api/pull` (streaming progress)
3. **`crates/runtime/src/hub.rs`** — Hugging Face Hub client (adapted from RustyClaw with MIT attribution, rewritten with typed `HubError` + `Classified`, no `anyhow`):
   - `search_gguf_models(query, limit)`
   - `list_gguf_files(repo_id)` (including `lfs.oid` SHA-256 + `size` + quantization parser)
   - `valid_repo_id` (strict path-traversal and metacharacter rejection)

#### Provider Integration Details
- When an instance starts and `GET /v1/models` succeeds:
  - If `auto_register_provider` is enabled, the gateway creates (or updates) a `ProviderConfig` with `label = instance.name`, `base_url = format!("http://127.0.0.1:{}/v1", instance.local_port)`, `api = ProviderApi::OpenAiCompat`, `credential = None`.
  - Immediately runs the existing provider catalog refresh so every model in `models_dir` becomes selectable in chats and thread model policies right away.
- When an instance stops, the gateway marks the instance `Stopped` and removes its auto-registered provider (or keeps user-edited providers untouched if the user detached it).
- When a new model finishes downloading into a running instance's `models_dir`, the gateway automatically refreshes the instance inventory and its linked provider's catalog.

---

### 4. UI Design (`crates/ui`)

Instead of RustyClaw's flat tab bar + text forms, we build a purposeful **Joshua Engine Manager** using `fc-dioxus` primitives (`SplitPane` / master-detail, `Card`, `Badge`, `Tabs`, `Table`, `Progress`, `Disclosure`, `Dialog`, `EmptyState`, `Stack`, `Cluster`, `Input`, `Select`, `Button`, `Text`):

#### Access Points
- **Dedicated `Joshua` dialog** (size `Xl` / workspace dialog) accessible from the **top menu** (without navigating away from the active chat, matching our recent dialog refactor) and also rendered inside `Settings → Joshua` / `/joshua` route so deep links continue to work.
- Zero duplicate icons in the same interface; all text verified by `readable_tests.rs` in light & dark modes.

#### Master-Detail Layout
- **Left rail (Instance list)**:
  - Compact list of configured Joshua instances (e.g. `Local Workstation`, `GPU Box (ssh://...)`).
  - Each row shows: instance name, host badge (`Local` / `SSH`), live status dot/badge (`Running`, `External`, `Stopped`, `Error`), and loaded/total model count (e.g. `2 / 7 models`).
  - Footer button: **`+ Add instance`** (opens a clean `InstanceFormDialog` for name, Local vs. SSH host, local/remote ports, `models_dir`, serve options, and auto-register provider toggle).
  - Empty state when no instances exist: one-click **`Add local Joshua`** preset button (defaults: `127.0.0.1:8331`, `~/models`, auto-register provider) or **`Add SSH host`**.

- **Right pane (Selected instance workspace)**:
  - **Header bar**: Instance name, host/endpoint summary, status badge, version pill (`joshua vX.Y.Z` or `Not installed`), linked provider status pill (`Provider active` / `Discover models`), and primary action buttons (`Start` / `Stop` / `Restart`, `Refresh`, `Edit`, `Delete`).
  - **Three focused tabs**:
    1. **Models** *(default tab — what users interact with most)*:
       - Shows every GGUF in `models_dir` + any loaded models from `/status`.
       - Clean table/list with columns: **Model** (id + quantization badge like `Q4_K_M`), **Size**, **Status** (`Loaded` with backend & `n_ctx` badge, or `On disk` — auto-loads on use), **Activity** (`in_flight / max_concurrency` when loaded), and **Actions** (`Load` / `Unload`, `Remove` with confirmation).
       - Active downloads targeting this instance appear inline at the top of the Models tab with `Progress` bar, speed/bytes, and `Cancel`.
       - Note banner when running: *"Models in `<models_dir>` load automatically on first request, or pre-load them here."*
    2. **Browse Hub** *(Bionic-inspired model discovery & download)*:
       - Search bar (`use_host_text` / `fc-dioxus` `Input`, cheap keystrokes) querying Hugging Face Hub for GGUF repos, sorted by downloads.
       - Two-column or expandable results: left/top shows matching repos (repo id, download count, likes, GGUF tag); selecting a repo loads its `.gguf` quantization files with **Quantization badge**, **File size**, **SHA-256 verified** indicator, and a one-click **`Download to <instance>`** button.
       - Downloading shows immediate inline progress and transitions the model straight into the **Models** tab upon completion.
    3. **Deploy & Config**:
       - **Engine binary card**: Detected `joshua` version and binary path on this host (local or SSH), **`Detect`**, **`Install Joshua`** / **`Update Joshua`** buttons, and a bounded live log viewer (`pre` / code block) streaming install/update output.
       - **Runtime configuration summary**: `models_dir`, local/remote ports, `device`, `n_ctx`, `tool_call_parser`, `workers`, `auto_register_provider`, with **`Edit configuration`** button.
       - **Ownership notice** (when `External` is detected): clearly explains that an externally-started Joshua server is answering on this port, so `Start`/`Stop`/`Update` are disabled to avoid interfering with it.

#### Performance & Reactivity Rules
- `JoshuaContent` reads only `use_snapshot(|s| s.joshua_instances.clone())` and `use_snapshot(|s| s.downloads.clone())` via memoized selectors, never reading `State::data` directly in render.
- Search inputs and form dialogs hold local `Signal<String>` drafts with `fc-dioxus` `Input` (no `value:` attribute), covered by `toolkit_rules.rs` and `typing_tests.rs`.

---

### 5. CLI Parity (`crates/app`)

Expand `agent206 joshua` subcommands so every gateway operation is scriptable headless:

- `agent206 joshua list` — list configured instances and status
- `agent206 joshua add <name> [--port 8331] [--models-dir ~/models] [--remote ssh://user@host] [--remote-port 8331] [--device auto] [--n-ctx N] [--no-provider]`
- `agent206 joshua remove <id-or-name>`
- `agent206 joshua start <id-or-name>`
- `agent206 joshua stop <id-or-name>`
- `agent206 joshua restart <id-or-name>`
- `agent206 joshua status [id-or-name]`
- `agent206 joshua install <id-or-name> [--update]`
- `agent206 joshua models <id-or-name>`
- `agent206 joshua load <id-or-name> <model> [--n-ctx N]`
- `agent206 joshua unload <id-or-name> <model-id>`
- `agent206 joshua delete-model <id-or-name> <path>`
- `agent206 joshua hub search <query> [--limit 20]`
- `agent206 joshua hub files <repo-id>`
- `agent206 joshua hub download <id-or-name> <repo-id> <file-path>`

Update `docs/cli.md` and `docs/status.md` accordingly.

---

## Testing Strategy

All tests deterministic, offline (mock HTTP server on `127.0.0.1:0` for Joshua API and HF Hub API), and generating model/repo names at runtime:

1. **Unit & protocol tests (`crates/runtime`)**:
   - `hub.rs`: repo ID validation (traversal/injection rejection), HF search & tree JSON parsing, `lfs.oid` SHA-256 extraction, quantization parsing.
   - `joshua/client.rs`: mock axum/TCP server testing `GET /v1/models`, `GET /status`, `POST /v1/models/load`, `POST /v1/models/unload`, malformed responses, and error classification.
   - `joshua/mod.rs`: multi-instance config validation (port collisions, privileged ports, path traversal on `delete_model` and `models_dir`), argv-safe local & SSH command construction (`--model-dir` + serve options), explicit ownership refusal when stopping/updating an `External` server.
2. **Gateway integration tests (`crates/runtime/src/gateway.rs`)**:
   - Multiple instances registered concurrently; per-instance `ProviderConfig` creation, protection while running, and cleanup on stop/restart.
   - Local Hub download flows through `Download` lifecycle with SHA-256 verification and refreshes instance inventory.
3. **UI & toolkit tests (`crates/ui`)**:
   - `toolkit_rules.rs` (no `fc-` classes, no raw `value:` inputs).
   - `joshua.rs` component tests (empty state, multi-instance selection, Models/Hub/Deploy tabs, External ownership gating, form validation).
   - `typing_tests.rs` & `streaming_tests.rs` regression checks.
   - `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, TUI & WASM web builds.
