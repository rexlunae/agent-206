//! Multi-instance Joshua engine configuration, runtime state, and Hugging Face Hub types.
//!
//! No model names, catalogs, limits, capabilities, or prices are hardcoded here:
//! every model fact comes from Joshua's HTTP API (`/v1/models`, `/status`) or the
//! Hugging Face Hub API at runtime.

pub mod build;
pub mod draft;
pub mod flags;

use crate::Id;
use serde::{Deserialize, Serialize};

/// Default loopback port for a local Joshua instance.
pub const DEFAULT_JOSHUA_PORT: u16 = 8331;
/// Default model directory on the target host.
pub const DEFAULT_JOSHUA_MODELS_DIR: &str = "~/models";
/// Context window (`--n-ctx`) a managed instance is started with when its
/// configuration sets none. Joshua's own default (4096 tokens) is smaller than
/// Agent 206's system prompt and tool list, so every run would fail with
/// Joshua's "Prompt too long". This is a launch setting, not a model fact:
/// Joshua still reports each loaded model's real window through its API.
pub const DEFAULT_JOSHUA_N_CTX: u32 = 16384;
/// Expert placement (`--expert-placement`) a managed instance is started with
/// when its configuration sets none. Joshua's own `auto` uploads the routed
/// experts to the GPU whenever the probe says the whole model fits; `host`
/// keeps them in host RAM and runs only the dense set on the GPU, so a MoE
/// model larger than VRAM runs with the accelerator instead of streaming
/// experts through device memory or refusing the extra bytes. Like `--n-ctx`
/// this is a launch setting, not a model fact.
pub const DEFAULT_JOSHUA_EXPERT_PLACEMENT: &str = "host";
/// Prefill chunk size (`--prefill-chunk` / `JOSHUA_PREFILL_CHUNK`) a managed
/// instance falls back to when neither its configuration (`flags`) nor (for
/// external daemons) the host's `JOSHUA_PREFILL_CHUNK` environment sets one.
/// Joshua's own default (1024) pairs with its 4096-token context window (~1.25
/// GiB attention workspace reserve), whereas Agent 206's 16384-token default
/// scales that reserve 4× (~5 GiB) and starves the auto VRAM expert cache on
/// 16 GiB GPUs. 512 keeps ~95% of 1024-token prefill throughput while returning
/// ~2.5 GiB of VRAM to cached experts.
pub const DEFAULT_JOSHUA_PREFILL_CHUNK: u32 = 512;
/// Lowest unprivileged port allowed for Joshua instances.
pub const MIN_JOSHUA_PORT: u16 = 1025;
/// Maximum lines retained in an instance's deploy/install output tail.
pub const MAX_DEPLOY_LOG_LINES: usize = 200;

fn default_true() -> bool {
    true
}

/// Where a Joshua instance runs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum JoshuaHost {
    /// Runs directly on the gateway host.
    #[default]
    Local,
    /// Runs on a remote host reached over verified SSH with local port forwarding (`-L`).
    Ssh {
        /// Validated `ssh://user@host[:port]` (or `user@host`) destination.
        endpoint: String,
        /// Loopback port on the remote host where `joshua serve` binds.
        remote_port: u16,
    },
}

impl JoshuaHost {
    pub fn is_remote(&self) -> bool {
        matches!(self, Self::Ssh { .. })
    }

    pub fn summary(&self) -> String {
        match self {
            Self::Local => "Local".to_owned(),
            Self::Ssh {
                endpoint,
                remote_port,
            } => format!("{endpoint} (:{remote_port})"),
        }
    }
}

/// Optional launch flags passed to `joshua serve`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoshuaServeOptions {
    /// Compute device backend (`auto`, `cpu`, `metal`, `cuda`, `opencl`, `vulkan`, `sycl`).
    #[serde(default)]
    pub device: Option<String>,
    /// Context window override (`--n-ctx`).
    #[serde(default)]
    pub n_ctx: Option<u32>,
    /// Where a MoE model's routed experts live on a GPU (`--expert-placement`:
    /// `auto`, `device` or `host`). `None` passes
    /// [`DEFAULT_JOSHUA_EXPERT_PLACEMENT`].
    #[serde(default)]
    pub expert_placement: Option<String>,
    /// Tool-call parser override (`--tool-call-parser`).
    #[serde(default)]
    pub tool_call_parser: Option<String>,
    /// Worker addresses (`--worker host:port`) for distributed placement.
    #[serde(default)]
    pub workers: Vec<String>,
    /// Every other `joshua serve` flag the instance sets, by its long name,
    /// in the order given. The fields above and the flags Agent 206 sets
    /// itself ([`MANAGED_JOSHUA_FLAGS`]) are never among them. `None` is a
    /// save from a client that predates these flags: the gateway keeps the
    /// stored list rather than erase it; the current editor always sends
    /// one, empty to clear them.
    #[serde(default)]
    pub flags: Option<Vec<JoshuaFlag>>,
}

impl JoshuaServeOptions {
    /// Every `joshua serve` flag these options give, after the instance's
    /// own `--model-dir` and `--addr`: the device, the context window and
    /// expert placement (always explicit, with Agent 206's defaults), the
    /// tool-call parser, workers, then [`JoshuaServeOptions::flags`]. An
    /// external `joshua serve` and the embedded engine get the same list.
    pub fn serve_flags(&self) -> Vec<String> {
        let set = |value: &Option<String>| {
            value
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let mut args = Vec::new();
        if let Some(device) = set(&self.device) {
            args.extend(["--device".to_owned(), device]);
        }
        // Always explicit: Joshua's own default window cannot hold a run's prompt.
        let n_ctx = self
            .n_ctx
            .filter(|v| *v > 0)
            .unwrap_or(DEFAULT_JOSHUA_N_CTX);
        args.extend(["--n-ctx".to_owned(), n_ctx.to_string()]);
        // Always explicit: keep routed experts in host RAM by default so a MoE
        // model larger than VRAM still runs with the GPU-built dense set.
        let placement = set(&self.expert_placement)
            .unwrap_or_else(|| DEFAULT_JOSHUA_EXPERT_PLACEMENT.to_owned());
        args.extend(["--expert-placement".to_owned(), placement]);
        if let Some(parser) = set(&self.tool_call_parser) {
            args.extend(["--tool-call-parser".to_owned(), parser]);
        }
        for worker in self
            .workers
            .iter()
            .map(|w| w.trim())
            .filter(|w| !w.is_empty())
        {
            args.extend(["--worker".to_owned(), worker.to_owned()]);
        }
        args.extend(self.flag_args());
        args
    }

    /// The command-line form of [`JoshuaServeOptions::flags`].
    pub fn flag_args(&self) -> Vec<String> {
        self.flag_list()
            .iter()
            .flat_map(JoshuaFlag::to_args)
            .collect()
    }

    /// The flags set, none when the list was not stated.
    pub fn flag_list(&self) -> &[JoshuaFlag] {
        self.flags.as_deref().unwrap_or_default()
    }

    /// Whether [`JoshuaServeOptions::flags`] explicitly sets long flag `name`.
    pub fn has_flag(&self, name: &str) -> bool {
        self.flag_list().iter().any(|flag| flag.name.trim() == name)
    }
}

/// `joshua serve` flags Agent 206 sets from an instance's own settings, or
/// that would take the loopback server out of its hands; an instance's
/// [`JoshuaServeOptions::flags`] may not name them. `n-ctx`, `device`,
/// `expert-placement`, `tool-call-parser` and `worker` have fields of their
/// own; `model-dir` and `addr` come from the instance; `api-key` is a vault
/// credential; `model` would start every launch on one model and TLS would
/// stop the gateway's plain-HTTP loopback client. `lora` and `lora-scaled`
/// apply adapters to a startup model, which a served model directory never
/// has, so Joshua refuses them at launch.
pub const MANAGED_JOSHUA_FLAGS: &[&str] = &[
    "model",
    "model-dir",
    "addr",
    "n-ctx",
    "device",
    "expert-placement",
    "tool-call-parser",
    "worker",
    "api-key",
    "tls-cert",
    "tls-key",
    "lora",
    "lora-scaled",
    "help",
];

/// One `joshua serve` flag an instance sets: `--name` alone for a switch,
/// `--name=value` for one value, `--name v1 v2` for several (`--lora-scaled
/// FNAME SCALE`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoshuaFlag {
    /// The long flag without its dashes (`prefix-cache-mib`).
    pub name: String,
    #[serde(default)]
    pub values: Vec<String>,
}

impl JoshuaFlag {
    pub fn to_args(&self) -> Vec<String> {
        match self.values.as_slice() {
            [] => vec![format!("--{}", self.name)],
            // `=` keeps a value that starts with `-` (a negative penalty) and
            // an optional value (`--prefetch-model=false`) attached.
            [value] => vec![format!("--{}={value}", self.name)],
            values => std::iter::once(format!("--{}", self.name))
                .chain(values.iter().cloned())
                .collect(),
        }
    }
}

/// What one `joshua serve` flag takes (Joshua's `serve_cli::ValueKind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JoshuaValueKind {
    Switch,
    Value,
    OptionalValue,
    Values,
}

/// One allowed value of a `joshua serve` flag.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoshuaChoice {
    pub name: String,
    #[serde(default)]
    pub help: Option<String>,
    /// The joshua cargo feature this value needs.
    #[serde(default)]
    pub feature: Option<String>,
}

/// One `joshua serve` flag, as Joshua's own option catalog describes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoshuaOptionSpec {
    pub name: String,
    #[serde(default)]
    pub heading: Option<String>,
    pub help: String,
    #[serde(default)]
    pub long_help: Option<String>,
    pub kind: JoshuaValueKind,
    pub values_per_use: usize,
    pub repeatable: bool,
    #[serde(default)]
    pub delimiter: Option<char>,
    #[serde(default)]
    pub value_names: Vec<String>,
    #[serde(default)]
    pub choices: Vec<JoshuaChoice>,
    #[serde(default)]
    pub defaults: Vec<String>,
    #[serde(default)]
    pub env: Option<String>,
    /// The joshua cargo feature this flag needs.
    #[serde(default)]
    pub feature: Option<String>,
}

/// A cargo feature of the joshua crate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoshuaFeature {
    pub name: String,
    pub summary: String,
    /// What a build with it needs beyond a Rust toolchain.
    #[serde(default)]
    pub needs: Option<String>,
    /// Whether the described build has it.
    pub enabled: bool,
}

/// Every `joshua serve` flag and cargo feature of one Joshua build.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoshuaOptionCatalog {
    /// The joshua crate version.
    pub version: String,
    pub features: Vec<JoshuaFeature>,
    pub options: Vec<JoshuaOptionSpec>,
}

/// A GPU backend `joshua` can be built with (a Cargo feature of the joshua
/// crate). Joshua picks the first one it was built with that works at
/// runtime, in the order of [`JoshuaBackend::ALL`], and falls back to CPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JoshuaBackend {
    Cuda,
    Metal,
    Opencl,
    Vulkan,
    Sycl,
}

impl JoshuaBackend {
    pub const ALL: [Self; 5] = [
        Self::Cuda,
        Self::Metal,
        Self::Opencl,
        Self::Vulkan,
        Self::Sycl,
    ];

    /// The joshua crate's Cargo feature for this backend.
    pub fn feature(self) -> &'static str {
        match self {
            Self::Cuda => "cuda",
            Self::Metal => "metal",
            Self::Opencl => "opencl",
            Self::Vulkan => "vulkan",
            Self::Sycl => "sycl",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Cuda => "CUDA (NVIDIA)",
            Self::Metal => "Metal (Apple)",
            Self::Opencl => "OpenCL",
            Self::Vulkan => "Vulkan",
            Self::Sycl => "SYCL (Intel oneAPI)",
        }
    }

    /// Whether Joshua treats this backend as early bring-up rather than a
    /// supported accelerator; such backends are never chosen automatically.
    pub fn experimental(self) -> bool {
        matches!(self, Self::Opencl | Self::Vulkan | Self::Sycl)
    }
}

impl std::str::FromStr for JoshuaBackend {
    type Err = UnknownJoshuaBackend;

    /// Parse a backend by its Cargo feature name (`cuda`, `metal`, ...).
    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|backend| backend.feature().eq_ignore_ascii_case(name.trim()))
            .ok_or_else(|| UnknownJoshuaBackend {
                name: name.to_owned(),
            })
    }
}

/// A backend name that is none of [`JoshuaBackend::ALL`]'s features.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown Joshua GPU backend '{name}' (expected cuda, metal, opencl, vulkan or sycl)")]
pub struct UnknownJoshuaBackend {
    pub name: String,
}

/// Which GPU backends a host can build and run, from probing it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoshuaHostBackends {
    /// Backends whose hardware or runtime and build toolkit were both found.
    #[serde(default)]
    pub ready: Vec<JoshuaBackend>,
    /// Backends whose hardware was found but whose build toolkit was not
    /// (an NVIDIA GPU without the CUDA toolkit's `nvcc`).
    #[serde(default)]
    pub missing_toolkit: Vec<JoshuaBackend>,
}

impl JoshuaHostBackends {
    /// The backends an install builds when the instance chooses none: every
    /// ready backend that is not experimental.
    pub fn recommended(&self) -> Vec<JoshuaBackend> {
        self.ready
            .iter()
            .copied()
            .filter(|backend| !backend.experimental())
            .collect()
    }
}

/// Persisted configuration for one Joshua engine instance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoshuaInstanceConfig {
    pub id: Id,
    /// Display name (also used as the auto-registered ProviderConfig label).
    pub name: String,
    pub host: JoshuaHost,
    /// Run Joshua as a library in the gateway process (its router served from
    /// our own Tokio runtime on the loopback port) instead of spawning the
    /// `joshua` executable. Local host only: an embedded engine has no SSH
    /// account, no installed binary and no vault-credentialed API token.
    #[serde(default)]
    pub embedded: bool,
    /// Local loopback port (`1025..=65535`). For SSH, this is the `-L` forwarded port.
    pub local_port: u16,
    /// Directory containing GGUF models on the target host (default `~/models`).
    pub models_dir: String,
    /// Optional `joshua serve` launch flags.
    #[serde(default)]
    pub options: JoshuaServeOptions,
    /// Optional vault credential name presented as `Authorization: Bearer <token>`
    /// through the vault broker (never a raw secret).
    #[serde(default)]
    pub credential: Option<String>,
    /// Automatically register and refresh an OpenAI-compatible provider while running.
    #[serde(default = "default_true")]
    pub auto_register_provider: bool,
    /// GPU backends to build `joshua` with on install or update. `None`
    /// builds the host's recommended backends, probed at install time.
    #[serde(default)]
    pub build_backends: Option<Vec<JoshuaBackend>>,
    /// Serve some of an embedded instance's API to outside tools on an
    /// address of the user's choosing (INT-113). Embedded instances only.
    #[serde(default)]
    pub expose: Option<JoshuaExposure>,
}

impl JoshuaInstanceConfig {
    /// Local loopback base URL (`http://127.0.0.1:<local_port>`).
    pub fn base_endpoint(&self) -> String {
        format!("http://127.0.0.1:{}", self.local_port)
    }

    /// OpenAI-compatible API base URL (`http://127.0.0.1:<local_port>/v1`).
    pub fn api_base_url(&self) -> String {
        format!("http://127.0.0.1:{}/v1", self.local_port)
    }
}

/// One family of Joshua's routes, served or not as a whole (Joshua's own
/// `server::ApiFamily`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JoshuaApi {
    /// OpenAI: models, chat and text completions, embeddings, responses.
    OpenAi,
    /// Anthropic: messages and token counting.
    Anthropic,
    /// Ollama: chat, generate, embeddings, tags, ps, show, version.
    Ollama,
    /// llama.cpp's server: completion, infill, tokenize, props, slots.
    LlamaCpp,
    /// Reranking and scoring (vLLM, Jina, Cohere).
    Rerank,
    /// Whisper transcription and translation.
    Audio,
    /// Status and metrics.
    Ops,
    /// Loading, unloading, pulling and deleting models.
    Management,
    /// Server-wide LoRA adapters.
    Lora,
}

impl JoshuaApi {
    pub const ALL: [Self; 9] = [
        Self::OpenAi,
        Self::Anthropic,
        Self::Ollama,
        Self::LlamaCpp,
        Self::Rerank,
        Self::Audio,
        Self::Ops,
        Self::Management,
        Self::Lora,
    ];

    /// The families an exposure serves unless the user picks others: the
    /// inference APIs outside tools speak. Status, model management and LoRA
    /// adapters change or reveal the server itself, so they are off.
    pub const COMPATIBLE: [Self; 6] = [
        Self::OpenAi,
        Self::Anthropic,
        Self::Ollama,
        Self::LlamaCpp,
        Self::Rerank,
        Self::Audio,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::OpenAi => "OpenAI",
            Self::Anthropic => "Anthropic",
            Self::Ollama => "Ollama",
            Self::LlamaCpp => "llama.cpp server",
            Self::Rerank => "Rerank and score",
            Self::Audio => "Audio transcription",
            Self::Ops => "Status and metrics",
            Self::Management => "Model management",
            Self::Lora => "LoRA adapters",
        }
    }

    /// Whether serving this family lets a caller change the server (load,
    /// pull or delete models, swap adapters) rather than only use it.
    pub fn changes_server(self) -> bool {
        matches!(self, Self::Management | Self::Lora)
    }
}

/// The certificate an exposure serves HTTPS with.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JoshuaExposureTls {
    /// Self-signed for the listen address, generated once and kept in the
    /// profile, so its fingerprint stays the same across restarts.
    #[default]
    Generated,
    /// The user's own PEM certificate chain and private key.
    Files { cert: String, key: String },
    /// Plain HTTP: only for a loopback listen address.
    Off,
}

/// Serving an embedded instance's API to outside tools (INT-113).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoshuaExposure {
    /// `host:port` to listen on, such as `0.0.0.0:11500` or `[::]:11500`.
    pub listen: String,
    /// The route families served there.
    pub apis: Vec<JoshuaApi>,
    /// Vault credential (an API key or token) callers present as
    /// `Authorization: Bearer` or `x-api-key`. The broker compares it; the
    /// gateway never holds its value. It must be bound to [`Self::origin`].
    pub credential: String,
    #[serde(default)]
    pub tls: JoshuaExposureTls,
    /// Host names or IP addresses outside tools use to reach the listener.
    /// The generated certificate names each of them, and the first is the
    /// advertised URL and the origin the credential is bound to. Required
    /// for a wildcard listen address, which no client can connect to.
    #[serde(default)]
    pub names: Vec<String>,
}

/// Where a running instance is served to outside tools, as its start found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoshuaExposed {
    /// The base URL outside tools use, such as `https://0.0.0.0:11500`.
    pub url: String,
    /// The SHA-256 fingerprint of the HTTPS certificate (`AB:CD:…`), to
    /// compare with what a client is shown; `None` over plain HTTP.
    pub fingerprint: Option<String>,
}

/// Why an exposure's settings cannot be used.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum JoshuaExposureError {
    #[error("`{0}` is not a host:port address to listen on")]
    Listen(String),
    #[error("choose at least one API to serve")]
    NoApis,
    #[error("name the vault credential outside tools must present")]
    NoCredential,
    #[error("plain HTTP is allowed only on a loopback address; use HTTPS for {0}")]
    PlainHttp(String),
    #[error("give both a certificate and a key file")]
    TlsFiles,
    #[error("only an embedded Joshua can be served to outside tools")]
    NotEmbedded,
    #[error("name the host or address outside tools use to reach {0}")]
    NoNames(String),
    #[error("`{0}` is not a host name or IP address")]
    Name(String),
}

impl JoshuaExposure {
    /// The parsed listen address.
    pub fn address(&self) -> Result<std::net::SocketAddr, JoshuaExposureError> {
        self.listen
            .trim()
            .parse()
            .map_err(|_| JoshuaExposureError::Listen(self.listen.clone()))
    }

    /// The host clients use: the first of [`Self::names`], else the listen
    /// address's IP. IPv6 addresses come bracketed.
    pub fn host(&self) -> Result<String, JoshuaExposureError> {
        let addr = self.address()?;
        match self.names.first() {
            Some(name) => exposure_host(name),
            None => Ok(match addr.ip() {
                std::net::IpAddr::V6(ip) => format!("[{ip}]"),
                std::net::IpAddr::V4(ip) => ip.to_string(),
            }),
        }
    }

    /// `https://host:port` (or `http://` without TLS), normalized as the
    /// vault normalizes origins (a default port is left out): the origin the
    /// credential must be bound to, and the URL outside tools are shown.
    pub fn origin(&self) -> Result<String, JoshuaExposureError> {
        let port = self.address()?.port();
        self.origin_on(port)
    }

    /// [`Self::origin`] with the port the listener actually bound (a listen
    /// port of 0 asks the system for one).
    pub fn origin_on(&self, port: u16) -> Result<String, JoshuaExposureError> {
        let scheme = if self.tls == JoshuaExposureTls::Off {
            "http"
        } else {
            "https"
        };
        let host = self.host()?;
        url::Url::parse(&format!("{scheme}://{host}:{port}"))
            .map(|url| url.origin().ascii_serialization())
            .map_err(|_| JoshuaExposureError::Name(host))
    }

    /// The names the generated certificate covers: each of [`Self::names`]
    /// (unbracketed), or the listen IP; loopback names too for a wildcard
    /// address, so tools on this machine can connect.
    pub fn certificate_names(&self) -> Result<Vec<String>, JoshuaExposureError> {
        let addr = self.address()?;
        let mut names = Vec::new();
        for name in &self.names {
            let host = exposure_host(name)?;
            names.push(
                host.trim_start_matches('[')
                    .trim_end_matches(']')
                    .to_owned(),
            );
        }
        if addr.ip().is_unspecified() {
            names.extend(["localhost".into(), "127.0.0.1".into(), "::1".into()]);
        } else if names.is_empty() {
            names.push(addr.ip().to_string());
        }
        names.dedup();
        Ok(names)
    }

    /// Check the settings on their own.
    pub fn validate(&self) -> Result<(), JoshuaExposureError> {
        let addr = self.address()?;
        if self.apis.is_empty() {
            return Err(JoshuaExposureError::NoApis);
        }
        if self.credential.trim().is_empty() {
            return Err(JoshuaExposureError::NoCredential);
        }
        for name in &self.names {
            exposure_host(name)?;
        }
        if addr.ip().is_unspecified() && self.names.is_empty() {
            return Err(JoshuaExposureError::NoNames(self.listen.clone()));
        }
        match &self.tls {
            JoshuaExposureTls::Off if !addr.ip().is_loopback() => {
                Err(JoshuaExposureError::PlainHttp(self.listen.clone()))
            }
            JoshuaExposureTls::Files { cert, key }
                if cert.trim().is_empty() || key.trim().is_empty() =>
            {
                Err(JoshuaExposureError::TlsFiles)
            }
            _ => Ok(()),
        }
    }
}

/// A host name or IP address as it goes in a URL (IPv6 bracketed), in the
/// one canonical spelling the URL parser, the vault origin and the
/// certificate all use (`127.1` is `127.0.0.1`), or why it cannot. An
/// unspecified address (`0.0.0.0`, `::`) names no machine, so it is refused.
fn exposure_host(name: &str) -> Result<String, JoshuaExposureError> {
    let refused = || JoshuaExposureError::Name(name.to_owned());
    let bare = name.trim().trim_start_matches('[').trim_end_matches(']');
    let ip = match bare.parse::<std::net::IpAddr>() {
        Ok(ip) => Some(ip),
        Err(_) => match url::Host::parse(bare).map_err(|_| refused())? {
            url::Host::Ipv4(ip) => Some(ip.into()),
            url::Host::Ipv6(ip) => Some(ip.into()),
            url::Host::Domain(domain) => {
                let plain = !domain.is_empty()
                    && !domain.starts_with(['-', '.'])
                    && domain
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
                return if plain { Ok(domain) } else { Err(refused()) };
            }
        },
    };
    match ip {
        Some(ip) if ip.is_unspecified() => Err(refused()),
        Some(std::net::IpAddr::V6(ip)) => Ok(format!("[{ip}]")),
        Some(std::net::IpAddr::V4(ip)) => Ok(ip.to_string()),
        None => Err(refused()),
    }
}

/// Live process ownership and reachability state for a Joshua instance.
///
/// Never persisted as running across gateway restarts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum JoshuaRunState {
    #[default]
    Stopped,
    Starting,
    Running {
        /// `true` when spawned and owned by this gateway; `false` when an external
        /// (user-managed) server answered on the configured port.
        managed: bool,
        pid: Option<u32>,
        version: Option<String>,
    },
    Error {
        message: String,
    },
}

impl JoshuaRunState {
    pub fn is_running(&self) -> bool {
        matches!(self, Self::Running { .. })
    }

    pub fn is_managed_running(&self) -> bool {
        matches!(self, Self::Running { managed: true, .. })
    }

    pub fn is_external(&self) -> bool {
        matches!(self, Self::Running { managed: false, .. })
    }
}

/// A model discovered on a Joshua instance (from `/v1/models`, `/status`, or `models_dir`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoshuaModelInfo {
    /// Model identifier as reported by `/v1/models` (or file stem when stopped).
    pub id: String,
    /// Relative path inside `models_dir`, when known.
    #[serde(default)]
    pub path: Option<String>,
    /// File size on disk in bytes, when known.
    #[serde(default)]
    pub size_bytes: Option<u64>,
    /// Parsed quantization tag (e.g. `Q4_K_M`), if present in the filename.
    #[serde(default)]
    pub quantization: Option<String>,
    /// Whether the model is currently loaded in memory on the server.
    #[serde(default)]
    pub loaded: bool,
    /// Active or advertised context window length, when known.
    #[serde(default)]
    pub n_ctx: Option<u32>,
    /// The context window the model was trained with (`max_context_length`
    /// from `/v1/models`), when the server reports it.
    #[serde(default)]
    pub max_context_length: Option<u32>,
    /// Compute backend label reported by `/status` (e.g. `cuda`, `metal`, `cpu`).
    #[serde(default)]
    pub backend: Option<String>,
    /// Active in-flight requests reported by `/status`.
    #[serde(default)]
    pub in_flight: Option<u32>,
    /// Max concurrency reported by `/status`.
    #[serde(default)]
    pub max_concurrency: Option<u32>,
}

/// Full runtime view of a configured Joshua instance included in `Snapshot`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoshuaInstanceState {
    pub config: JoshuaInstanceConfig,
    #[serde(default)]
    pub run_state: JoshuaRunState,
    /// Where the last start served the instance to outside tools (INT-113);
    /// meaningful only while it is running.
    #[serde(default)]
    pub exposed: Option<JoshuaExposed>,
    /// Detected `joshua --version` output on this host, if checked.
    #[serde(default)]
    pub installed_version: Option<String>,
    /// Detected path to the `joshua` binary on this host, if checked.
    #[serde(default)]
    pub binary_path: Option<String>,
    /// Linked `ProviderConfig.id` when registered as a provider.
    #[serde(default)]
    pub provider_id: Option<Id>,
    /// Latest known model inventory for this instance.
    #[serde(default)]
    pub models: Vec<JoshuaModelInfo>,
    /// Whether an install or update job is currently running on this host.
    #[serde(default)]
    pub deploy_running: bool,
    /// Bounded tail of deploy/install output lines.
    #[serde(default)]
    pub deploy_log: Vec<String>,
    /// GPU backends found on this host by the last refresh or install.
    #[serde(default)]
    pub host_backends: Option<JoshuaHostBackends>,
    /// The backends of the build this instance installed and launches, each
    /// build in its own root; `None` for an instance installed before builds
    /// had their own roots, which launches any `joshua` on the host account.
    #[serde(default)]
    pub installed_backends: Option<Vec<JoshuaBackend>>,
    /// The joshua repository commit the detected executable was built from,
    /// as Cargo recorded it, when known.
    #[serde(default)]
    pub installed_commit: Option<String>,
    /// The joshua repository's newest commit (its default branch), as last
    /// checked, when known.
    #[serde(default)]
    pub latest_commit: Option<String>,
}

/// Where Agent 206 installs each Joshua build, relative to the host account's
/// `$HOME`: `<dir>/<key>/bin/joshua`, the key being the build's sorted Cargo
/// features joined by `-`, or `cpu`.
pub const JOSHUA_BUILDS_DIR: &str = ".cargo/joshua-builds";

/// The backends of the build whose executable is at `path`, when `path` is
/// inside one of Agent 206's build roots; `None` for any other executable.
pub fn joshua_build_at(path: &str) -> Option<Vec<JoshuaBackend>> {
    let marker = format!("/{JOSHUA_BUILDS_DIR}/");
    let (_, rest) = path.rsplit_once(&marker)?;
    let key = rest.strip_suffix("/bin/joshua")?;
    if key == "cpu" {
        return Some(Vec::new());
    }
    key.split('-').map(|name| name.parse().ok()).collect()
}

/// Whether two commit ids name the same commit, either possibly abbreviated.
pub fn same_commit(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim().to_ascii_lowercase(), b.trim().to_ascii_lowercase());
    a.len().min(b.len()) >= 7 && (a.starts_with(&b) || b.starts_with(&a))
}

impl JoshuaInstanceState {
    /// The backends the joshua this instance runs was built with: what it
    /// installed, else the build the detected executable's path names (one
    /// installed by another instance on the same account); `None` when the
    /// executable was built outside Agent 206 or none was found.
    pub fn built_backends(&self) -> Option<Vec<JoshuaBackend>> {
        self.installed_backends
            .clone()
            .or_else(|| joshua_build_at(self.binary_path.as_deref()?))
    }

    /// Whether the detected executable was built from an older commit than
    /// the repository's newest, when both are known.
    pub fn behind_latest(&self) -> bool {
        match (&self.installed_commit, &self.latest_commit) {
            (Some(installed), Some(latest)) => !same_commit(installed, latest),
            _ => false,
        }
    }

    pub fn new(config: JoshuaInstanceConfig) -> Self {
        Self {
            config,
            run_state: JoshuaRunState::Stopped,
            exposed: None,
            installed_version: None,
            binary_path: None,
            provider_id: None,
            models: Vec::new(),
            deploy_running: false,
            deploy_log: Vec::new(),
            host_backends: None,
            installed_backends: None,
            installed_commit: None,
            latest_commit: None,
        }
    }

    pub fn loaded_count(&self) -> usize {
        self.models.iter().filter(|m| m.loaded).count()
    }

    pub fn push_deploy_line(&mut self, line: String) {
        self.deploy_log.push(line);
        let overflow = self.deploy_log.len().saturating_sub(MAX_DEPLOY_LOG_LINES);
        if overflow > 0 {
            self.deploy_log.drain(..overflow);
        }
    }
}

/// Where a model catalog search or download originates.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ModelSource {
    #[default]
    HuggingFace,
    OpenFace,
}

impl ModelSource {
    pub const ALL: [Self; 2] = [Self::HuggingFace, Self::OpenFace];

    pub fn id(self) -> &'static str {
        match self {
            Self::HuggingFace => "huggingface",
            Self::OpenFace => "openface",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::HuggingFace => "Hugging Face",
            Self::OpenFace => "OpenFace",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::HuggingFace => {
                "Direct HTTPS downloads from Hugging Face Hub with LFS SHA-256 verification."
            }
            Self::OpenFace => {
                "Peer-to-peer BitTorrent v2 swarm from OpenFace mirrors with manifest SHA-256 verification."
            }
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "huggingface" | "hf" | "hugging-face" => Some(Self::HuggingFace),
            "openface" | "of" | "open-face" => Some(Self::OpenFace),
            _ => None,
        }
    }
}

/// An HTTPS catalog mirror published by OpenFace (`/api/v1/mirrors`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenFaceMirror {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub region: String,
    pub url: String,
    #[serde(default)]
    pub primary: bool,
}

/// Split-shard metadata parsed from multi-part GGUF filenames such as
/// `model-Q4_K_M-00001-of-00004.gguf`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GgufSplitInfo {
    /// Common path stem without `-NNNNN-of-MMMMM.gguf`, preserving any subdirectory.
    pub group_key: String,
    /// 1-based shard index (`1..=total`).
    pub index: u16,
    /// Total shard count (`>= 2`).
    pub total: u16,
}

/// A logical downloadable GGUF entry in a repository: either a single `.gguf`
/// file or a multi-chunk split GGUF set grouped into one item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GgufModelEntry {
    /// Stable key identifying this entry inside its repository.
    pub group_key: String,
    /// Human-readable file or group name (without the `-00001-of-0000N` suffix).
    pub display_name: String,
    pub quantization: Option<String>,
    pub total_bytes: u64,
    pub parts: Vec<HubGgufFile>,
    /// True when single-file or when all shards `1..=total` are present.
    pub complete_set: bool,
    /// True when every part has a published SHA-256 digest.
    pub all_have_sha256: bool,
}

impl GgufModelEntry {
    pub fn is_split(&self) -> bool {
        self.parts.len() > 1
            || self
                .parts
                .first()
                .and_then(|part| part.split.as_ref())
                .is_some()
    }

    pub fn expected_parts(&self) -> u16 {
        self.parts
            .first()
            .and_then(|part| part.split.as_ref())
            .map_or(self.parts.len() as u16, |split| split.total)
    }

    pub fn file_paths(&self) -> Vec<String> {
        self.parts.iter().map(|part| part.path.clone()).collect()
    }
}

/// Parse standard `llama.cpp` / Hugging Face split GGUF naming
/// (`<prefix>-00001-of-00004.gguf`, case-insensitive `.gguf` / `-of-`).
pub fn parse_gguf_split(path: &str) -> Option<GgufSplitInfo> {
    let lower = path.to_ascii_lowercase();
    if !lower.ends_with(".gguf") {
        return None;
    }
    let stem = &path[..path.len() - ".gguf".len()];
    let (dir_prefix, file_stem) = match stem.rsplit_once('/') {
        Some((dir, name)) => (Some(dir), name),
        None => (None, stem),
    };
    let lower_stem = file_stem.to_ascii_lowercase();
    let of_pos = lower_stem.rfind("-of-")?;
    let total_str = &file_stem[of_pos + 4..];
    if !(2..=6).contains(&total_str.len()) || !total_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let before_of = &file_stem[..of_pos];
    let dash_pos = before_of.rfind('-')?;
    let index_str = &before_of[dash_pos + 1..];
    if !(2..=6).contains(&index_str.len()) || !index_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let base_name = &before_of[..dash_pos];
    if base_name.is_empty() {
        return None;
    }
    let index: u16 = index_str.parse().ok()?;
    let total: u16 = total_str.parse().ok()?;
    if total < 2 || index == 0 || index > total {
        return None;
    }
    let group_key = match dir_prefix {
        Some(dir) => format!("{dir}/{base_name}"),
        None => base_name.to_owned(),
    };
    Some(GgufSplitInfo {
        group_key,
        index,
        total,
    })
}

/// Whether raw repository `path` names a non-standalone GGUF companion or
/// sidecar file (such as a multimodal projector `mmproj`, importance matrix
/// `imatrix`, or standalone MTP/Engram companion under `MTP/` or `engram/`).
///
/// Only checks literal directory names (`mtp`, `engram`); use
/// [`is_local_companion_gguf_path`] for flattened local download directories
/// shaped `<org>--<repo>--MTP/...` or `<org>--<repo>--engram/...`.
pub fn is_companion_gguf_path(path: &str) -> bool {
    let normalized = path.replace('\\', "/");
    let mut parts = normalized.rsplit('/');
    let Some(filename) = parts.next() else {
        return false;
    };
    let lower_name = filename.to_ascii_lowercase();
    let stem = lower_name.strip_suffix(".gguf").unwrap_or(&lower_name);

    // Literal companion directories (e.g. `MTP/...`, `engram/...`).
    for dir in parts {
        let lower_dir = dir.to_ascii_lowercase();
        if matches!(lower_dir.as_str(), "mtp" | "engram") {
            return true;
        }
    }

    // Standalone multimodal projectors (`mmproj-*.gguf`, `*-mmproj-*.gguf`, `*-mmproj.gguf`).
    if stem == "mmproj"
        || stem.starts_with("mmproj-")
        || stem.starts_with("mmproj_")
        || stem.ends_with("-mmproj")
        || stem.ends_with("_mmproj")
        || stem.contains("-mmproj-")
        || stem.contains("_mmproj_")
    {
        return true;
    }

    // Importance matrices (`imatrix.gguf`, `imatrix-*.gguf`, `imatrix_*.gguf`).
    // Quantized models built *with* an imatrix (`model-Q4_K_M-imatrix.gguf`)
    // remain standalone models and are intentionally not matched here.
    if stem == "imatrix" || stem.starts_with("imatrix-") || stem.starts_with("imatrix_") {
        return true;
    }

    // Standalone MTP draft heads (`mtp-*.gguf`, `mtp_*.gguf`).
    if stem.starts_with("mtp-") || stem.starts_with("mtp_") {
        return true;
    }

    false
}

/// Companion GGUF check for local `models_dir` scans: includes everything
/// matched by [`is_companion_gguf_path`] plus flattened download directories
/// ending in `--mtp` or `--engram` (e.g. `<org>--<repo>--MTP/...`).
pub fn is_local_companion_gguf_path(path: &str) -> bool {
    if is_companion_gguf_path(path) {
        return true;
    }
    let normalized = path.replace('\\', "/");
    let mut parts = normalized.rsplit('/');
    let _filename = parts.next();
    parts.any(|dir| {
        let lower_dir = dir.to_ascii_lowercase();
        lower_dir.ends_with("--mtp") || lower_dir.ends_with("--engram")
    })
}

/// Exact shard formatting components `(index_width, of_sep, total_str, ext)` so
/// `group_gguf_files` only groups shards whose names follow the exact sibling
/// pattern that Joshua and `delete_model_file` treat as one split set.
fn split_format_key(path: &str) -> Option<(usize, String, String, String)> {
    let normalized = path.replace('\\', "/");
    let file_name = normalized.rsplit('/').next()?;
    let dot_pos = file_name.rfind('.')?;
    let stem = &file_name[..dot_pos];
    let ext = &file_name[dot_pos..];
    let lower_stem = stem.to_ascii_lowercase();
    let of_pos = lower_stem.rfind("-of-")?;
    let of_sep = &stem[of_pos..of_pos + 4];
    let total_str = &stem[of_pos + 4..];
    let before_of = &stem[..of_pos];
    let dash_pos = before_of.rfind('-')?;
    let index_width = before_of[dash_pos + 1..].len();
    Some((
        index_width,
        of_sep.to_owned(),
        total_str.to_owned(),
        ext.to_owned(),
    ))
}

/// Collapse split GGUF shards (`*-00001-of-0000N.gguf`) into unified logical
/// entries while preserving single-file GGUFs in deterministic sorted order.
pub fn group_gguf_files(files: &[HubGgufFile]) -> Vec<GgufModelEntry> {
    type SplitKey = (String, u16, Option<(usize, String, String, String)>);
    let mut split_groups: std::collections::BTreeMap<SplitKey, Vec<HubGgufFile>> =
        std::collections::BTreeMap::new();
    let mut entries = Vec::new();

    for file in files {
        let split = file.split.clone().or_else(|| parse_gguf_split(&file.path));
        if let Some(info) = split {
            let mut part = file.clone();
            part.split = Some(info.clone());
            split_groups
                .entry((info.group_key, info.total, split_format_key(&file.path)))
                .or_default()
                .push(part);
        } else {
            let display_name = file
                .path
                .rsplit('/')
                .next()
                .unwrap_or(&file.path)
                .to_owned();
            entries.push(GgufModelEntry {
                group_key: file.path.clone(),
                display_name,
                quantization: file.quantization.clone(),
                total_bytes: file.size_bytes,
                all_have_sha256: file.sha256.is_some(),
                complete_set: true,
                parts: vec![file.clone()],
            });
        }
    }

    let mut key_counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for (group_key, _, _) in split_groups.keys() {
        *key_counts.entry(group_key.clone()).or_default() += 1;
    }

    for ((group_key, total, format), mut parts) in split_groups {
        parts.sort_by_key(|part| part.split.as_ref().map_or(0, |s| s.index));
        let mut seen_indices = std::collections::BTreeSet::new();
        for part in &parts {
            if let Some(split) = &part.split {
                seen_indices.insert(split.index);
            }
        }
        let complete_set = seen_indices.len() == usize::from(total)
            && (1..=total).all(|i| seen_indices.contains(&i));
        let total_bytes = parts
            .iter()
            .fold(0u64, |acc, p| acc.saturating_add(p.size_bytes));
        let quantization = parts.iter().find_map(|p| p.quantization.clone());
        let all_have_sha256 = parts.iter().all(|p| p.sha256.is_some());
        let display_name = format!(
            "{}.gguf",
            group_key.rsplit('/').next().unwrap_or(&group_key)
        );
        let entry_key = if key_counts.get(&group_key).copied().unwrap_or(0) > 1 {
            match format {
                Some((width, of_sep, total_str, ext)) => {
                    format!("{group_key}#{total}:{width}:{of_sep}:{total_str}:{ext}")
                }
                None => format!("{group_key}#{total}"),
            }
        } else {
            group_key
        };
        entries.push(GgufModelEntry {
            group_key: entry_key,
            display_name,
            quantization,
            total_bytes,
            parts,
            complete_set,
            all_have_sha256,
        });
    }

    entries.sort_by(|a, b| a.group_key.cmp(&b.group_key));
    entries
}

/// A model repository returned by a model source search (Hugging Face or OpenFace).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubModelSummary {
    pub repo_id: String,
    pub downloads: u64,
    pub likes: u64,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub source: ModelSource,
    /// Active BitTorrent swarm seeders, when reported by OpenFace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seeders: Option<u64>,
    /// Total repository size in bytes, when reported by the catalog.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_size_bytes: Option<u64>,
}

/// A downloadable `.gguf` file inside a model repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubGgufFile {
    /// File path within the repository (e.g. `model-Q4_K_M.gguf`).
    pub path: String,
    /// File size in bytes.
    pub size_bytes: u64,
    /// Parsed quantization tag (e.g. `Q4_K_M`), if detected from the filename.
    #[serde(default)]
    pub quantization: Option<String>,
    /// SHA-256 digest from catalog metadata, used for integrity verification.
    #[serde(default)]
    pub sha256: Option<String>,
    /// Direct download URL (HTTPS for Hugging Face; torrent or webseed URL for OpenFace).
    pub download_url: String,
    #[serde(default)]
    pub source: ModelSource,
    /// Split-shard metadata when this file is part of a multi-chunk GGUF model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<GgufSplitInfo>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exposure(listen: &str, names: &[&str], tls: JoshuaExposureTls) -> JoshuaExposure {
        JoshuaExposure {
            listen: listen.into(),
            apis: JoshuaApi::COMPATIBLE.to_vec(),
            credential: "tools".into(),
            tls,
            names: names.iter().map(|n| (*n).to_owned()).collect(),
        }
    }

    #[test]
    fn an_exposure_origin_is_normalized_as_the_vault_normalizes_it() {
        let https = exposure("0.0.0.0:443", &["Box.Local"], JoshuaExposureTls::Generated);
        assert_eq!(https.origin().unwrap(), "https://box.local");
        let http = exposure("127.0.0.1:80", &[], JoshuaExposureTls::Off);
        assert_eq!(http.origin().unwrap(), "http://127.0.0.1");
        let v6 = exposure("[::1]:11500", &[], JoshuaExposureTls::Off);
        assert_eq!(v6.origin().unwrap(), "http://[::1]:11500");
        let named = exposure(
            "0.0.0.0:0",
            &["fe80::1", "box"],
            JoshuaExposureTls::Generated,
        );
        assert_eq!(named.origin_on(9).unwrap(), "https://[fe80::1]:9");
    }

    #[test]
    fn parse_gguf_split_recognizes_standard_shards_and_rejects_invalid_ones() {
        let shard = parse_gguf_split("Q4_K_M/model-Q4_K_M-00002-of-00004.gguf").unwrap();
        assert_eq!(shard.group_key, "Q4_K_M/model-Q4_K_M");
        assert_eq!(shard.index, 2);
        assert_eq!(shard.total, 4);

        assert_eq!(parse_gguf_split("model-Q4_K_M.gguf"), None);
        assert_eq!(parse_gguf_split("model-00001-of-00001.gguf"), None);
        assert_eq!(parse_gguf_split("model-00005-of-00004.gguf"), None);
        assert_eq!(parse_gguf_split("model-00000-of-00004.gguf"), None);
        assert_eq!(parse_gguf_split("model-00001-of-00004.bin"), None);
    }

    #[test]
    fn group_gguf_files_combines_shards_and_detects_incomplete_sets() {
        let make = |path: &str, size: u64, quant: &str, sha: Option<&str>| HubGgufFile {
            path: path.to_owned(),
            size_bytes: size,
            quantization: Some(quant.to_owned()),
            sha256: sha.map(str::to_owned),
            download_url: format!("https://example.test/{path}"),
            source: ModelSource::HuggingFace,
            split: parse_gguf_split(path),
        };
        let files = vec![
            make("big-Q4_K_M-00002-of-00002.gguf", 200, "Q4_K_M", Some("aa")),
            make("big-Q4_K_M-00001-of-00002.gguf", 100, "Q4_K_M", Some("bb")),
            make("small-Q8_0.gguf", 50, "Q8_0", Some("cc")),
            make("partial-Q6_K-00001-of-00003.gguf", 30, "Q6_K", None),
        ];
        let grouped = group_gguf_files(&files);
        assert_eq!(grouped.len(), 3);

        let big = grouped
            .iter()
            .find(|e| e.group_key == "big-Q4_K_M")
            .unwrap();
        assert_eq!(big.display_name, "big-Q4_K_M.gguf");
        assert_eq!(big.total_bytes, 300);
        assert_eq!(big.parts.len(), 2);
        assert_eq!(big.parts[0].path, "big-Q4_K_M-00001-of-00002.gguf");
        assert_eq!(big.parts[1].path, "big-Q4_K_M-00002-of-00002.gguf");
        assert!(big.complete_set);
        assert!(big.all_have_sha256);

        let partial = grouped
            .iter()
            .find(|e| e.group_key == "partial-Q6_K")
            .unwrap();
        assert!(!partial.complete_set);
        assert!(!partial.all_have_sha256);
        assert_eq!(partial.expected_parts(), 3);

        let small = grouped
            .iter()
            .find(|e| e.group_key == "small-Q8_0.gguf")
            .unwrap();
        assert!(!small.is_split());
        assert!(small.complete_set);
    }

    #[test]
    fn a_wildcard_exposure_names_the_hosts_its_certificate_covers() {
        let bare = exposure("0.0.0.0:11500", &[], JoshuaExposureTls::Generated);
        assert_eq!(
            bare.validate(),
            Err(JoshuaExposureError::NoNames("0.0.0.0:11500".into()))
        );
        let named = exposure(
            "0.0.0.0:11500",
            &["box.local", "[fe80::1]", "192.168.1.20"],
            JoshuaExposureTls::Generated,
        );
        assert_eq!(named.validate(), Ok(()));
        assert_eq!(
            named.certificate_names().unwrap(),
            [
                "box.local",
                "fe80::1",
                "192.168.1.20",
                "localhost",
                "127.0.0.1",
                "::1"
            ]
        );
        let one = exposure("192.168.1.20:11500", &[], JoshuaExposureTls::Generated);
        assert_eq!(one.certificate_names().unwrap(), ["192.168.1.20"]);
        let odd = exposure("127.0.0.1:1", &["127.1"], JoshuaExposureTls::Generated);
        assert_eq!(odd.origin().unwrap(), "https://127.0.0.1:1");
        assert_eq!(odd.certificate_names().unwrap(), ["127.0.0.1"]);
        for bad in [
            "a b",
            "-x",
            "x/y",
            "x:1",
            "",
            "192.168.1.256",
            "0.0.0.0",
            "::",
            "[::]",
        ] {
            let bad = exposure("0.0.0.0:1", &[bad], JoshuaExposureTls::Generated);
            assert!(
                matches!(bad.validate(), Err(JoshuaExposureError::Name(_))),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn commits_compare_by_prefix() {
        let full = "0123456789abcdef0123456789abcdef01234567";
        assert!(same_commit("0123456", full));
        assert!(same_commit(full, &full.to_ascii_uppercase()));
        assert!(!same_commit("012345", full), "too short to trust");
        assert!(!same_commit("1123456", full));
    }

    #[test]
    fn a_build_is_named_by_its_root() {
        let at = |key: &str| format!("/home/u/{JOSHUA_BUILDS_DIR}/{key}/bin/joshua");
        assert_eq!(joshua_build_at(&at("cpu")), Some(Vec::new()));
        assert_eq!(
            joshua_build_at(&at("cuda-vulkan")),
            Some(vec![JoshuaBackend::Cuda, JoshuaBackend::Vulkan])
        );
        assert_eq!(joshua_build_at(&at("cuda-bogus")), None);
        assert_eq!(joshua_build_at("/home/u/.cargo/bin/joshua"), None);
        assert_eq!(
            joshua_build_at(&format!("/home/u/{JOSHUA_BUILDS_DIR}/cuda/bin/other")),
            None
        );
    }

    #[test]
    fn companion_gguf_paths_are_distinguished_from_standalone_models() {
        let tag = uuid::Uuid::new_v4().simple().to_string();
        for companion in [
            format!("MTP/mtp-{tag}-Q4_K_M.gguf"),
            format!("mtp-{tag}-Q8_0.gguf"),
            "mmproj-BF16.gguf".to_string(),
            format!("{tag}-mmproj-F16.gguf"),
            format!("imatrix_{tag}.gguf"),
            format!("engram/{tag}-BF16.gguf"),
        ] {
            assert!(
                is_companion_gguf_path(&companion),
                "expected repo companion: {companion}"
            );
            assert!(
                is_local_companion_gguf_path(&companion),
                "expected local companion: {companion}"
            );
        }
        // Flattened local download folders (`<org>--<repo>--MTP` / `--engram`)
        // are companion directories only in local scans, not raw Hub paths.
        for flattened in [
            format!("org--{tag}--MTP/draft.gguf"),
            format!("release--engram/{tag}.gguf"),
            format!("release--mtp/{tag}.gguf"),
        ] {
            assert!(
                !is_companion_gguf_path(&flattened),
                "raw repo folder with `--` must not be hidden: {flattened}"
            );
            assert!(
                is_local_companion_gguf_path(&flattened),
                "flattened local folder must be recognized: {flattened}"
            );
        }
        let engram_p1 = format!("{tag}-Engram-UD-IQ2_XXS-00001-of-00002.gguf");
        let engram_p2 = format!("{tag}-Engram-UD-IQ2_XXS-00002-of-00002.gguf");
        for model in [
            format!("{tag}-Q4_K_M.gguf"),
            format!("{tag}-Q4_K_M-imatrix.gguf"),
            format!("BF16/{tag}-BF16-00001-of-00003.gguf"),
            format!("UD-Q4_K_XL/{tag}-UD-Q4_K_XL-00001-of-00004.gguf"),
            engram_p1.clone(),
            engram_p2.clone(),
        ] {
            assert!(
                !is_companion_gguf_path(&model),
                "expected runnable model: {model}"
            );
            assert!(
                !is_local_companion_gguf_path(&model),
                "expected runnable local model: {model}"
            );
        }

        // Complete numbered split sets with Engram in their stem stay intact
        // through companion filtering and collapse into one logical download.
        let hub_files: Vec<HubGgufFile> = [engram_p1, engram_p2]
            .into_iter()
            .filter(|path| !is_companion_gguf_path(path))
            .map(|path| HubGgufFile {
                split: parse_gguf_split(&path),
                download_url: format!("https://example.invalid/{path}"),
                path,
                size_bytes: 1024,
                quantization: Some("IQ2_XXS".to_owned()),
                sha256: None,
                source: ModelSource::HuggingFace,
            })
            .collect();
        let grouped = group_gguf_files(&hub_files);
        assert_eq!(grouped.len(), 1);
        assert!(grouped[0].complete_set);
        assert_eq!(grouped[0].parts.len(), 2);

        // Mixed-padding shards must NOT collapse into one complete download set.
        let mixed_files: Vec<HubGgufFile> = [
            format!("{tag}-00001-of-00002.gguf"),
            format!("{tag}-02-of-00002.gguf"),
        ]
        .into_iter()
        .map(|path| HubGgufFile {
            split: parse_gguf_split(&path),
            download_url: format!("https://example.invalid/{path}"),
            path,
            size_bytes: 1024,
            quantization: None,
            sha256: None,
            source: ModelSource::HuggingFace,
        })
        .collect();
        let mixed_grouped = group_gguf_files(&mixed_files);
        assert_eq!(mixed_grouped.len(), 2);
        assert!(mixed_grouped.iter().all(|entry| !entry.complete_set));
        assert_ne!(mixed_grouped[0].group_key, mixed_grouped[1].group_key);
        assert_eq!(mixed_grouped[0].display_name, format!("{tag}.gguf"));
        assert_eq!(mixed_grouped[1].display_name, format!("{tag}.gguf"));
    }
}
