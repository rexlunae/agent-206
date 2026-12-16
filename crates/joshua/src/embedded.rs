//! The embedded server: Joshua's engine and router hosted on our async runtime.
//!
//! `start` binds the instance's loopback port, builds Joshua's `ServerState`
//! (model directory manager, no startup model — the first request naming a
//! model loads it, as with `joshua serve --model-dir`), and serves Joshua's
//! own `create_router` on that listener. The returned [`EmbeddedServer`] owns
//! the task: `is_alive` reports whether the server is still serving, and
//! `stop` gracefully shuts the listener down.

use a206_core::{DEFAULT_JOSHUA_EXPERT_PLACEMENT, DEFAULT_JOSHUA_N_CTX, JoshuaInstanceConfig};
use joshua::{
    engine::{ComputeBackend, EngineOptions},
    placement::ExpertPlacement,
    server::{self, ModelManager, ModelRegistry, ServerMetrics, ServerState},
    tools::ToolCallFormat,
};
use std::{
    net::{Ipv4Addr, SocketAddr},
    path::Path,
    sync::Arc,
};
use tokio::{net::TcpListener, task::JoinHandle};
use tokio_util::sync::CancellationToken;

/// Why an embedded Joshua server could not start or serve.
#[derive(Debug, thiserror::Error)]
pub enum EmbeddedError {
    #[error("device '{device}' is not one of auto, cpu, metal, cuda, opencl, vulkan, sycl")]
    Device { device: String },
    #[error(
        "expert placement '{placement}' is not one of auto, device, host (aliases gpu, vram, cpu, ram)"
    )]
    ExpertPlacement { placement: String },
    #[error("tool-call parser '{parser}' is not recognized by this Joshua build")]
    ToolCallParser { parser: String },
    #[error(
        "this build of Agent 206 has no embedded Joshua {device} backend; use --device cpu or auto, or build with the matching a206-joshua feature"
    )]
    DeviceNotBuilt { device: String },
    #[error("embedded Joshua does not support distributed workers")]
    WorkersUnsupported,
    #[error("the configured model directory could not be created")]
    ModelsDirectory(#[source] std::io::Error),
    #[error("could not listen on 127.0.0.1:{port} for the embedded Joshua server")]
    Bind {
        port: u16,
        #[source]
        source: std::io::Error,
    },
}

impl EmbeddedError {
    /// The client-facing kind of this failure, as `a206_core::ErrorKind`.
    pub fn kind(&self) -> a206_core::ErrorKind {
        use a206_core::ErrorKind;
        match self {
            Self::Device { .. }
            | Self::DeviceNotBuilt { .. }
            | Self::ExpertPlacement { .. }
            | Self::ToolCallParser { .. }
            | Self::WorkersUnsupported => ErrorKind::InvalidRequest,
            Self::ModelsDirectory(_) => ErrorKind::Storage,
            Self::Bind { source, .. } if source.kind() == std::io::ErrorKind::AddrInUse => {
                ErrorKind::Conflict
            }
            Self::Bind { .. } => ErrorKind::Unavailable,
        }
    }
}

/// The engine settings an embedded server runs its models with, parsed from
/// the instance's serve options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineSettings {
    pub n_ctx: u32,
    pub device: ComputeBackend,
    pub expert_placement: ExpertPlacement,
    pub tool_call_parser: Option<ToolCallFormat>,
}

impl EngineSettings {
    /// The `EngineOptions` Joshua's model directory manager builds each
    /// loaded model with.
    pub fn engine_options(&self) -> EngineOptions {
        EngineOptions::with_n_ctx(self.n_ctx)
            .backend(self.device)
            .expert_placement(self.expert_placement)
            .tool_call_parser(self.tool_call_parser)
    }
}

fn parse_device(device: Option<&str>) -> Result<ComputeBackend, EmbeddedError> {
    let trimmed = device
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("auto");
    let (backend, accelerator) = match trimmed {
        "auto" => return Ok(ComputeBackend::Auto),
        "cpu" => return Ok(ComputeBackend::Cpu),
        "metal" => (ComputeBackend::Metal, a206_core::JoshuaBackend::Metal),
        "cuda" => (ComputeBackend::Cuda, a206_core::JoshuaBackend::Cuda),
        "opencl" => (ComputeBackend::OpenCl, a206_core::JoshuaBackend::Opencl),
        "vulkan" => (ComputeBackend::Vulkan, a206_core::JoshuaBackend::Vulkan),
        "sycl" => (ComputeBackend::Sycl, a206_core::JoshuaBackend::Sycl),
        other => {
            return Err(EmbeddedError::Device {
                device: other.to_owned(),
            });
        }
    };
    // The embedded engine can only use an accelerator this build of Agent 206
    // was compiled with; refusing here names the reason at save/start time
    // instead of failing every model load.
    if !gpu_backends().contains(&accelerator) {
        return Err(EmbeddedError::DeviceNotBuilt {
            device: trimmed.to_owned(),
        });
    }
    Ok(backend)
}

fn parse_expert_placement(placement: Option<&str>) -> Result<ExpertPlacement, EmbeddedError> {
    let trimmed = placement
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_JOSHUA_EXPERT_PLACEMENT);
    trimmed
        .parse::<ExpertPlacement>()
        .map_err(|_| EmbeddedError::ExpertPlacement {
            placement: trimmed.to_owned(),
        })
}

fn parse_tool_call_parser(parser: Option<&str>) -> Result<Option<ToolCallFormat>, EmbeddedError> {
    let Some(trimmed) = parser.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    ToolCallFormat::parse_override(trimmed).map_err(|_| EmbeddedError::ToolCallParser {
        parser: trimmed.to_owned(),
    })
}

/// Map a configured instance's serve options to the engine settings an
/// embedded server runs with. The same defaults as `joshua serve` launched by
/// Agent 206 apply: the instance `--n-ctx` (or [`DEFAULT_JOSHUA_N_CTX`]) and
/// the `host` expert placement (or the configured one).
pub fn engine_settings(config: &JoshuaInstanceConfig) -> Result<EngineSettings, EmbeddedError> {
    if config
        .options
        .workers
        .iter()
        .any(|worker| !worker.trim().is_empty())
    {
        return Err(EmbeddedError::WorkersUnsupported);
    }
    let n_ctx = config
        .options
        .n_ctx
        .filter(|v| *v > 0)
        .unwrap_or(DEFAULT_JOSHUA_N_CTX);
    Ok(EngineSettings {
        n_ctx,
        device: parse_device(config.options.device.as_deref())?,
        expert_placement: parse_expert_placement(config.options.expert_placement.as_deref())?,
        tool_call_parser: parse_tool_call_parser(config.options.tool_call_parser.as_deref())?,
    })
}

/// A running embedded Joshua server in this process.
pub struct EmbeddedServer {
    addr: SocketAddr,
    shutdown: CancellationToken,
    task: JoinHandle<Result<(), std::io::Error>>,
}

impl EmbeddedServer {
    /// Start serving `models_dir` (already resolved on this host) on the
    /// instance's loopback port.
    ///
    /// The listen socket is bound before returning, so a successful `start`
    /// means the port is ours and the server answers; a bind failure is this
    /// call's error, not a background one.
    pub async fn start(
        config: &JoshuaInstanceConfig,
        models_dir: &Path,
    ) -> Result<Self, EmbeddedError> {
        let settings = Arc::new(engine_settings(config)?);
        tokio::fs::create_dir_all(models_dir)
            .await
            .map_err(EmbeddedError::ModelsDirectory)?;
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, config.local_port));
        let listener = TcpListener::bind(addr)
            .await
            .map_err(|source| EmbeddedError::Bind {
                port: config.local_port,
                source,
            })?;
        let addr = listener.local_addr().unwrap_or(addr);

        // One set of options is shared by every model the directory loads.
        let engine_options: Arc<dyn Fn(&Path) -> EngineOptions + Send + Sync> = {
            let settings = Arc::clone(&settings);
            Arc::new(move |_path| settings.engine_options())
        };
        let manager = ModelManager {
            model_dir: models_dir.to_path_buf(),
            engine_options,
            npu_backend: None,
            max_concurrency: None,
            max_output_tokens: None,
            allow_private_pull: false,
            #[cfg(feature = "distributed")]
            workers: Vec::new(),
            #[cfg(feature = "distributed")]
            cluster_key: None,
        };
        let state = Arc::new(ServerState {
            models: ModelRegistry::default(),
            manager: Some(manager),
            whisper: None,
            api_key: None,
            cors_origins: Vec::new(),
            reasoning_format: Default::default(),
            metrics: Arc::new(ServerMetrics::default()),
            responses: Default::default(),
            allow_runtime_lora: false,
        });
        let router = server::create_router(state);
        let shutdown = CancellationToken::new();
        let stop = shutdown.clone();
        let task = tokio::spawn(async move {
            axum::serve(listener, router)
                .with_graceful_shutdown(async move { stop.cancelled().await })
                .await
        });
        tracing::info!(
            addr = %addr,
            models_dir = %models_dir.display(),
            n_ctx = settings.n_ctx,
            "embedded Joshua server listening"
        );
        Ok(Self {
            addr,
            shutdown,
            task,
        })
    }

    /// The loopback address the embedded server is bound to.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Whether the server task is still serving (not finished or aborted).
    pub fn is_alive(&self) -> bool {
        !self.task.is_finished()
    }

    /// Gracefully stop serving and wait for the accept loop to end.
    pub async fn stop(mut self) {
        self.shutdown.cancel();
        // Bounded: graceful shutdown can wait on in-flight requests, and a
        // stop must not hang the gateway. An unfinished task is aborted.
        let joined =
            match tokio::time::timeout(std::time::Duration::from_secs(5), &mut self.task).await {
                Ok(joined) => joined,
                Err(_) => {
                    self.task.abort();
                    (&mut self.task).await
                }
            };
        match joined {
            Ok(Ok(())) => {}
            Ok(Err(err)) => tracing::warn!(
                error = &err as &dyn std::error::Error,
                "embedded Joshua server stopped with an I/O error"
            ),
            Err(err) => tracing::warn!(
                error = &err as &dyn std::error::Error,
                "embedded Joshua server task ended before its stop"
            ),
        }
    }
}

impl Drop for EmbeddedServer {
    /// Dropping an embedded server without `stop` (a gateway dropped or
    /// reopened) still releases its port and ends its task.
    fn drop(&mut self) {
        self.shutdown.cancel();
        self.task.abort();
    }
}

/// The GPU backends this build of the embedded engine can use: the `joshua`
/// Cargo features this crate enables, CPU always being available.
pub fn gpu_backends() -> Vec<a206_core::JoshuaBackend> {
    let mut backends = Vec::new();
    if cfg!(feature = "cuda") {
        backends.push(a206_core::JoshuaBackend::Cuda);
    }
    if cfg!(feature = "metal") {
        backends.push(a206_core::JoshuaBackend::Metal);
    }
    if cfg!(feature = "opencl") {
        backends.push(a206_core::JoshuaBackend::Opencl);
    }
    if cfg!(feature = "vulkan") {
        backends.push(a206_core::JoshuaBackend::Vulkan);
    }
    if cfg!(feature = "sycl") {
        backends.push(a206_core::JoshuaBackend::Sycl);
    }
    backends
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{Id, JoshuaHost, JoshuaServeOptions};

    fn config(port: u16, options: JoshuaServeOptions) -> JoshuaInstanceConfig {
        JoshuaInstanceConfig {
            id: Id::new_v4(),
            name: "Embedded".into(),
            host: JoshuaHost::Local,
            embedded: true,
            local_port: port,
            models_dir: "~/models".into(),
            options,
            credential: None,
            auto_register_provider: true,
            build_backends: None,
        }
    }

    #[test]
    fn engine_settings_apply_the_instance_defaults() {
        let settings = engine_settings(&config(0, JoshuaServeOptions::default())).unwrap();
        assert_eq!(settings.n_ctx, DEFAULT_JOSHUA_N_CTX);
        assert_eq!(settings.device, ComputeBackend::Auto);
        assert_eq!(settings.expert_placement, ExpertPlacement::Host);
        assert_eq!(settings.tool_call_parser, None);
        let options = settings.engine_options();
        assert_eq!(options.n_ctx, DEFAULT_JOSHUA_N_CTX);
        assert_eq!(options.expert_placement, ExpertPlacement::Host);
    }

    #[test]
    fn engine_settings_parse_the_configured_options() {
        let settings = engine_settings(&config(
            0,
            JoshuaServeOptions {
                device: Some(" cpu ".into()),
                n_ctx: Some(4096),
                expert_placement: Some("gpu".into()),
                tool_call_parser: Some("auto".into()),
                workers: Vec::new(),
            },
        ))
        .unwrap();
        assert_eq!(settings.n_ctx, 4096);
        assert_eq!(settings.device, ComputeBackend::Cpu);
        assert_eq!(settings.expert_placement, ExpertPlacement::Device);
        assert_eq!(settings.tool_call_parser, None);
        // A zero context is what "unset" means, as in the launched server.
        let zero = engine_settings(&config(
            0,
            JoshuaServeOptions {
                n_ctx: Some(0),
                ..Default::default()
            },
        ))
        .unwrap();
        assert_eq!(zero.n_ctx, DEFAULT_JOSHUA_N_CTX);
    }

    #[test]
    fn engine_settings_reject_what_an_embedded_server_cannot_run() {
        assert!(matches!(
            engine_settings(&config(
                0,
                JoshuaServeOptions {
                    device: Some("tpu".into()),
                    ..Default::default()
                },
            )),
            Err(EmbeddedError::Device { .. })
        ));
        // An accelerator this build was not compiled with is refused by name.
        if !gpu_backends().contains(&a206_core::JoshuaBackend::Cuda) {
            assert!(matches!(
                engine_settings(&config(
                    0,
                    JoshuaServeOptions {
                        device: Some("cuda".into()),
                        ..Default::default()
                    },
                )),
                Err(EmbeddedError::DeviceNotBuilt { .. })
            ));
        }
        assert!(matches!(
            engine_settings(&config(
                0,
                JoshuaServeOptions {
                    expert_placement: Some("disk".into()),
                    ..Default::default()
                },
            )),
            Err(EmbeddedError::ExpertPlacement { .. })
        ));
        assert!(matches!(
            engine_settings(&config(
                0,
                JoshuaServeOptions {
                    tool_call_parser: Some("no-such-parser".into()),
                    ..Default::default()
                },
            )),
            Err(EmbeddedError::ToolCallParser { .. })
        ));
        assert!(matches!(
            engine_settings(&config(
                0,
                JoshuaServeOptions {
                    workers: vec!["10.0.0.2:9000".into()],
                    ..Default::default()
                },
            )),
            Err(EmbeddedError::WorkersUnsupported)
        ));
    }

    async fn free_port() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap().port()
    }

    #[tokio::test]
    async fn the_embedded_server_answers_the_joshua_api_and_stops_with_its_port() {
        let dir = tempfile::tempdir().unwrap();
        let models = dir.path().join("models");
        let port = free_port().await;
        let server = EmbeddedServer::start(&config(port, JoshuaServeOptions::default()), &models)
            .await
            .unwrap();
        assert_eq!(server.addr().port(), port);
        assert!(server.is_alive());
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .unwrap();
        let base = format!("http://127.0.0.1:{port}");

        // An empty model directory is a valid, empty inventory, and status
        // reports the embedded engine's own version.
        let models_body: serde_json::Value = http
            .get(format!("{base}/v1/models"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(models_body["object"], "list");
        assert_eq!(models_body["data"], serde_json::json!([]));
        let status = http.get(format!("{base}/status")).send().await.unwrap();
        assert!(status.status().is_success());
        let status_body: serde_json::Value = status.json().await.unwrap();
        assert!(status_body["version"].is_string());

        // Loading a model the directory does not hold is a typed 404, not a
        // crash of the embedded server.
        let missing = format!("missing-{}", Id::new_v4().simple());
        let refused = http
            .post(format!("{base}/v1/models/load"))
            .json(&serde_json::json!({ "model": missing }))
            .send()
            .await
            .unwrap();
        assert_eq!(refused.status().as_u16(), 404);

        // Stopping releases the loopback port.
        server.stop().await;
        let rebound = TcpListener::bind(("127.0.0.1", port)).await;
        assert!(rebound.is_ok(), "port was not released: {rebound:?}");
    }

    #[tokio::test]
    async fn a_port_already_held_is_a_conflict_and_nothing_is_left_serving() {
        let dir = tempfile::tempdir().unwrap();
        let held = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = held.local_addr().unwrap().port();
        let refused = EmbeddedServer::start(
            &config(port, JoshuaServeOptions::default()),
            &dir.path().join("models"),
        )
        .await;
        let Err(err) = refused else {
            panic!("a held port must refuse to start an embedded server");
        };
        assert!(matches!(err, EmbeddedError::Bind { port: p, .. } if p == port));
        assert_eq!(err.kind(), a206_core::ErrorKind::Conflict);
    }
}
