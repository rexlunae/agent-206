//! The embedded server: Joshua's engine and router hosted on our async runtime.
//!
//! `start` parses the instance's serve flags with Joshua's own definition
//! (`joshua::serve_cli`, the same flags an external `joshua serve` gets),
//! builds the server state those flags describe (a model directory manager, no
//! startup model: the first request naming a model loads it), and exposes an
//! in-process [`EmbeddedHandle`] that calls Joshua's `axum::Router` directly
//! via `tower::ServiceExt::oneshot` without binding or traversing a loopback
//! TCP socket. An authenticated TCP listener is opened only when
//! [`EmbeddedServer::expose`] is called for outside tools (INT-113).

use a206_core::{
    DEFAULT_JOSHUA_PREFILL_CHUNK, JoshuaBackend, JoshuaChoice, JoshuaFeature, JoshuaInstanceConfig,
    JoshuaOptionCatalog, JoshuaOptionSpec, JoshuaValueKind,
};
use axum::{body::Body, http::Request, response::Response};
use joshua::serve_cli::{self, ServeArgs, ValueKind};
use std::{net::SocketAddr, path::Path};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

/// Why an in-process dispatch to an embedded Joshua router failed.
#[derive(Debug, thiserror::Error)]
pub enum EmbeddedDispatchError {
    #[error("the embedded Joshua server has stopped")]
    Stopped,
}

/// Why an embedded Joshua server could not start or serve.
#[derive(Debug, thiserror::Error)]
pub enum EmbeddedError {
    #[error(
        "this build of Agent 206 has no embedded Joshua {device} backend; use --device cpu or auto, or build with the matching a206-joshua feature"
    )]
    DeviceNotBuilt { device: String },
    #[error("embedded Joshua does not support distributed workers")]
    WorkersUnsupported,
    #[error("Joshua refused the instance's serve flags")]
    Flags(#[source] clap::Error),
    #[error(
        "an embedded engine cannot find joshua-npu-shim to isolate the NPU plugin ({detail}); set --npu-in-process, set JOSHUA_NPU_SHIM for the gateway, or run joshua as a daemon"
    )]
    NpuShim { detail: String },
    #[error("the embedded Joshua server state could not be built")]
    Prepare(#[source] serve_cli::ServeError),
    #[error("the embedded Joshua server state could not be built")]
    PrepareTask(#[source] tokio::task::JoinError),
    #[error("the configured model directory could not be created")]
    ModelsDirectory(#[source] std::io::Error),
    #[error("could not listen on {addr} to serve Joshua to outside tools")]
    ExposeBind {
        addr: SocketAddr,
        #[source]
        source: std::io::Error,
    },
}

impl EmbeddedError {
    /// The client-facing kind of this failure, as `a206_core::ErrorKind`.
    pub fn kind(&self) -> a206_core::ErrorKind {
        use a206_core::ErrorKind;
        match self {
            Self::DeviceNotBuilt { .. }
            | Self::WorkersUnsupported
            | Self::Flags(_)
            | Self::NpuShim { .. } => ErrorKind::InvalidRequest,
            Self::Prepare(_) | Self::PrepareTask(_) => ErrorKind::Unavailable,
            Self::ModelsDirectory(_) => ErrorKind::Storage,
            Self::ExposeBind { source, .. } if source.kind() == std::io::ErrorKind::AddrInUse => {
                ErrorKind::Conflict
            }
            Self::ExposeBind { .. } => ErrorKind::Unavailable,
        }
    }
}

/// The flags the embedded server is configured with: the instance's model
/// directory, then the same serve flags an external `joshua serve` gets, plus
/// Agent 206's default `--prefill-chunk` when the instance did not set one
/// (embedded flag parsing ignores the gateway environment).
pub fn serve_flags(config: &JoshuaInstanceConfig, models_dir: &Path) -> Vec<std::ffi::OsString> {
    let mut flags = vec!["--model-dir".into(), models_dir.as_os_str().to_owned()];
    flags.extend(config.options.serve_flags().into_iter().map(Into::into));
    if !config.options.has_flag("prefill-chunk") {
        flags.push("--prefill-chunk".into());
        flags.push(DEFAULT_JOSHUA_PREFILL_CHUNK.to_string().into());
    }
    flags
}

/// Parse the instance's serve flags with Joshua's definition, ignoring the
/// gateway's own `JOSHUA_*` environment.
fn parse(config: &JoshuaInstanceConfig, models_dir: &Path) -> Result<ServeArgs, EmbeddedError> {
    if config
        .options
        .workers
        .iter()
        .any(|worker| !worker.trim().is_empty())
    {
        return Err(EmbeddedError::WorkersUnsupported);
    }
    let args = serve_cli::parse_flags(serve_flags(config, models_dir), false)
        .map_err(EmbeddedError::Flags)?;
    // The embedded engine can only use an accelerator this build of Agent 206
    // was compiled with; refusing here names the reason at save/start time
    // instead of failing every model load.
    let device = config
        .options
        .device
        .as_deref()
        .map(str::trim)
        .unwrap_or_default();
    if let Ok(backend) = device.parse::<JoshuaBackend>()
        && !gpu_backends().contains(&backend)
    {
        return Err(EmbeddedError::DeviceNotBuilt {
            device: device.to_owned(),
        });
    }
    // An isolated NPU plugin runs in Joshua's helper executable, which Joshua
    // looks for beside the running program: Agent 206 here, which does not
    // ship one.
    if let Some(plugin) = &args.load.npu_plugin
        && !args.load.npu_in_process
    {
        joshua::npu::ShimBackend::locate(plugin.clone())
            .map_err(|detail| EmbeddedError::NpuShim { detail })?;
    }
    Ok(args)
}

/// Check that an embedded server could start with this configuration: its
/// flags parse, and name no GPU this build lacks.
pub fn check(config: &JoshuaInstanceConfig) -> Result<(), EmbeddedError> {
    parse(config, Path::new(&config.models_dir)).map(drop)
}

/// Inspect a local GGUF file's header with Joshua's own [`GgufFacts::is_model`]
/// check. Returns `Some(true)` for a standalone model (or part 1 of a split
/// model), `Some(false)` for a companion/adapter/projector/non-primary shard or
/// standalone MTP sidecar, and `None` if the file does not have a parseable
/// GGUF header.
pub fn is_runnable_gguf_header(path: &Path) -> Option<bool> {
    joshua::model_info::GgufFacts::read(path)
        .ok()
        .map(|facts| facts.is_model())
}

/// Check an external `joshua serve`'s flags with the same definition, so a
/// value Joshua refuses (`--mirostat=3`) is refused when the instance is
/// saved rather than when it starts. A flag this build does not know is let
/// through (the daemon may be a newer joshua that has it), and so is a
/// missing prerequisite the daemon may read from its own environment.
pub fn check_daemon(config: &JoshuaInstanceConfig) -> Result<(), EmbeddedError> {
    let flags = serve_flags(config, Path::new(&config.models_dir));
    match serve_cli::parse_flags(flags, false) {
        Ok(_) => Ok(()),
        // A flag a newer daemon may know, or a prerequisite the daemon may
        // take from its own environment (`JOSHUA_MLOCK_HOT_WEIGHTS` for
        // `--mlock-weight-budget`), which may be another host's.
        Err(err)
            if matches!(
                err.kind(),
                clap::error::ErrorKind::UnknownArgument
                    | clap::error::ErrorKind::MissingRequiredArgument
            ) =>
        {
            Ok(())
        }
        Err(err) => Err(EmbeddedError::Flags(err)),
    }
}

/// In-process handle to a running embedded Joshua router.
///
/// Cheap to clone (`Arc`-backed `axum::Router`) and safe to hold across
/// `.await` without keeping the gateway's Joshua manager locked.
#[derive(Clone)]
pub struct EmbeddedHandle {
    router: axum::Router,
    shutdown: CancellationToken,
}

impl EmbeddedHandle {
    /// Wrap an existing `axum::Router` and shutdown token as an in-process handle.
    pub fn from_router(router: axum::Router, shutdown: CancellationToken) -> Self {
        Self { router, shutdown }
    }

    /// Whether the underlying embedded server is still running.
    pub fn is_alive(&self) -> bool {
        !self.shutdown.is_cancelled()
    }

    /// Resolves once the underlying embedded server has been stopped.
    pub async fn cancelled(&self) {
        self.shutdown.cancelled().await;
    }

    /// Dispatch one HTTP request directly into Joshua's `axum::Router`
    /// in-process, with zero loopback TCP sockets or port binding.
    pub async fn call(&self, request: Request<Body>) -> Result<Response, EmbeddedDispatchError> {
        if self.shutdown.is_cancelled() {
            return Err(EmbeddedDispatchError::Stopped);
        }
        // `axum::Router` implements `Service<Request<Body>, Error = Infallible>`.
        let router = self.router.clone();
        let response = tokio::select! {
            res = router.oneshot(request) => match res {
                Ok(response) => response,
                Err(infallible) => match infallible {},
            },
            _ = self.shutdown.cancelled() => return Err(EmbeddedDispatchError::Stopped),
        };
        Ok(response)
    }
}

/// A running embedded Joshua server in this process.
pub struct EmbeddedServer {
    /// The served state, shared with any router exposed to outside tools.
    state: joshua::server::AppState,
    /// The in-process router served to the gateway via [`Self::handle`].
    router: axum::Router,
    shutdown: CancellationToken,
    /// The listener serving outside tools, while there is one (INT-113).
    exposed: Option<Exposed>,
}

/// A listener serving some of the API to outside tools.
struct Exposed {
    addr: SocketAddr,
    handle: axum_server::Handle<SocketAddr>,
    task: JoinHandle<Result<(), std::io::Error>>,
}

/// How long a stop waits for in-flight requests before it cuts them off.
const STOP_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

impl EmbeddedServer {
    /// Start an embedded Joshua instance for `models_dir` (already resolved on
    /// this host) without binding a loopback TCP socket.
    ///
    /// Gateway callers talk to the engine directly through [`Self::handle`];
    /// a TCP listener is opened only if [`Self::expose`] is called for outside
    /// tools (INT-113).
    pub async fn start(
        config: &JoshuaInstanceConfig,
        models_dir: &Path,
    ) -> Result<Self, EmbeddedError> {
        let args = parse(config, models_dir)?;
        tokio::fs::create_dir_all(models_dir)
            .await
            .map_err(EmbeddedError::ModelsDirectory)?;

        // Building the state can read files (a Whisper model, a chat
        // template), so it runs off the async workers. `--addr` and TLS are
        // never among an instance's flags: the gateway owns the lifecycle.
        let prepared = tokio::task::spawn_blocking(move || args.prepare())
            .await
            .map_err(EmbeddedError::PrepareTask)?
            .map_err(EmbeddedError::Prepare)?;
        let state = prepared.state;
        let router = joshua::server::create_router(state.clone());
        let shutdown = CancellationToken::new();
        tracing::info!(
            models_dir = %models_dir.display(),
            "embedded Joshua engine ready (in-process)"
        );
        Ok(Self {
            state,
            router,
            shutdown,
            exposed: None,
        })
    }

    /// Return a cheap in-process dispatch handle to this embedded engine.
    pub fn handle(&self) -> EmbeddedHandle {
        EmbeddedHandle {
            router: self.router.clone(),
            shutdown: self.shutdown.clone(),
        }
    }

    /// A router for outside tools (INT-113): this server's own state, so the
    /// same models and caches, with only `apis` mounted and every request
    /// behind `check`. The caller serves it on the listener it chose.
    pub fn exposed_router(
        &self,
        apis: &[a206_core::JoshuaApi],
        check: std::sync::Arc<dyn crate::KeyCheck>,
    ) -> axum::Router {
        crate::exposure::router(self.state.clone(), apis, check)
    }

    /// Serve [`Self::exposed_router`] on `addr`, over HTTPS with `tls` when
    /// given, until this server stops (INT-113). Replaces an earlier one.
    /// Returns the bound address (a port of 0 asks the system for one).
    pub async fn expose(
        &mut self,
        addr: SocketAddr,
        tls: Option<axum_server::tls_rustls::RustlsConfig>,
        apis: &[a206_core::JoshuaApi],
        check: std::sync::Arc<dyn crate::KeyCheck>,
    ) -> Result<SocketAddr, EmbeddedError> {
        if let Some(earlier) = self.exposed.take() {
            earlier.stop().await;
        }
        let bound = std::net::TcpListener::bind(addr)
            .and_then(|listener| {
                listener.set_nonblocking(true)?;
                let bound = listener.local_addr()?;
                Ok((listener, bound))
            })
            .map_err(|source| EmbeddedError::ExposeBind { addr, source });
        let (listener, bound) = bound?;
        let router = self.exposed_router(apis, check);
        let handle = axum_server::Handle::new();
        let server = match tls {
            Some(tls) => axum_server::from_tcp_rustls(listener, tls).map(|server| {
                let server = server.handle(handle.clone());
                tokio::spawn(async move { server.serve(router.into_make_service()).await })
            }),
            None => axum_server::from_tcp(listener).map(|server| {
                let server = server.handle(handle.clone());
                tokio::spawn(async move { server.serve(router.into_make_service()).await })
            }),
        };
        let task = server.map_err(|source| EmbeddedError::ExposeBind { addr, source })?;
        tracing::info!(addr = %bound, "embedded Joshua served to outside tools");
        self.exposed = Some(Exposed {
            addr: bound,
            handle,
            task,
        });
        Ok(bound)
    }

    /// Where outside tools reach this server, while it is exposed.
    pub fn exposed_addr(&self) -> Option<SocketAddr> {
        self.exposed.as_ref().map(|exposed| exposed.addr)
    }

    /// Whether the embedded engine is still active (not stopped).
    pub fn is_alive(&self) -> bool {
        !self.shutdown.is_cancelled()
    }

    /// Gracefully stop any exposed listener and mark the embedded handle closed.
    pub async fn stop(mut self) {
        self.shutdown.cancel();
        if let Some(exposed) = self.exposed.take() {
            exposed.stop().await;
        }
    }
}

impl Drop for EmbeddedServer {
    /// Dropping an embedded server without `stop` (a gateway dropped or
    /// reopened) still releases any exposed port and cancels in-process calls.
    fn drop(&mut self) {
        self.shutdown.cancel();
        if let Some(exposed) = &self.exposed {
            exposed.handle.shutdown();
            exposed.task.abort();
        }
    }
}

impl Exposed {
    /// Stop accepting, give in-flight requests [`STOP_GRACE`], then end.
    async fn stop(mut self) {
        self.handle.graceful_shutdown(Some(STOP_GRACE));
        let joined = match tokio::time::timeout(STOP_GRACE * 2, &mut self.task).await {
            Ok(joined) => joined,
            Err(_) => {
                self.task.abort();
                (&mut self.task).await
            }
        };
        if let Ok(Err(err)) = joined {
            tracing::warn!(
                error = &err as &dyn std::error::Error,
                "Joshua's listener for outside tools stopped with an I/O error"
            );
        }
    }
}

/// The GPU backends this build of the embedded engine can use: the `joshua`
/// Cargo features it was built with, CPU always being available.
pub fn gpu_backends() -> Vec<JoshuaBackend> {
    let built = serve_cli::build_features();
    JoshuaBackend::ALL
        .into_iter()
        .filter(|backend| built.iter().any(|name| name == backend.feature()))
        .collect()
}

/// The embedded engine's option catalog: every `joshua serve` flag and
/// joshua cargo feature, from Joshua's own definition.
pub fn option_catalog() -> JoshuaOptionCatalog {
    let catalog = serve_cli::catalog();
    JoshuaOptionCatalog {
        version: catalog.version,
        features: catalog
            .features
            .into_iter()
            .map(|f| JoshuaFeature {
                name: f.name,
                summary: f.summary,
                needs: f.needs,
                enabled: f.enabled,
            })
            .collect(),
        options: catalog
            .options
            .into_iter()
            .map(|o| JoshuaOptionSpec {
                name: o.name,
                heading: o.heading,
                help: o.help,
                long_help: o.long_help,
                kind: match o.kind {
                    ValueKind::Switch => JoshuaValueKind::Switch,
                    ValueKind::Value => JoshuaValueKind::Value,
                    ValueKind::OptionalValue => JoshuaValueKind::OptionalValue,
                    ValueKind::Values => JoshuaValueKind::Values,
                },
                values_per_use: o.values_per_use,
                repeatable: o.repeatable,
                delimiter: o.delimiter,
                value_names: o.value_names,
                choices: o
                    .choices
                    .into_iter()
                    .map(|c| JoshuaChoice {
                        name: c.name,
                        help: c.help,
                        feature: c.feature,
                    })
                    .collect(),
                defaults: o.defaults,
                env: o.env,
                feature: o.feature,
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{
        DEFAULT_JOSHUA_EXPERT_PLACEMENT, DEFAULT_JOSHUA_N_CTX, DEFAULT_JOSHUA_PREFILL_CHUNK, Id,
        JoshuaFlag, JoshuaHost, JoshuaServeOptions,
    };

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
            expose: None,
        }
    }

    #[test]
    fn the_embedded_server_gets_the_flags_an_external_one_would() {
        let config = config(
            0,
            JoshuaServeOptions {
                device: Some(" cpu ".into()),
                n_ctx: Some(4096),
                flags: Some(vec![JoshuaFlag {
                    name: "prefix-cache-mib".into(),
                    values: vec!["0".into()],
                }]),
                ..Default::default()
            },
        );
        let flags = serve_flags(&config, Path::new("/models"));
        let flags: Vec<&str> = flags.iter().map(|f| f.to_str().unwrap()).collect();
        assert_eq!(
            flags,
            [
                "--model-dir",
                "/models",
                "--device",
                "cpu",
                "--n-ctx",
                "4096",
                "--expert-placement",
                DEFAULT_JOSHUA_EXPERT_PLACEMENT,
                "--prefix-cache-mib=0",
                "--prefill-chunk",
                &DEFAULT_JOSHUA_PREFILL_CHUNK.to_string(),
            ]
        );
        let args = parse(&config, Path::new("/models")).unwrap();
        assert_eq!(args.load.n_ctx, 4096);
        assert_eq!(
            args.load.prefill_chunk,
            DEFAULT_JOSHUA_PREFILL_CHUNK as usize
        );
        assert_eq!(args.prefix_cache_mib, Some(0));
        // An explicit `--prefill-chunk` in `flags` overrides Agent 206's default.
        let explicit = self::config(
            0,
            JoshuaServeOptions {
                flags: Some(vec![JoshuaFlag {
                    name: "prefill-chunk".into(),
                    values: vec!["1024".into()],
                }]),
                ..Default::default()
            },
        );
        let explicit_args = parse(&explicit, Path::new("/models")).unwrap();
        assert_eq!(explicit_args.load.prefill_chunk, 1024);
        // Unset, the context window is Agent 206's default, not Joshua's.
        let args = parse(
            &self::config(0, JoshuaServeOptions::default()),
            Path::new("/models"),
        )
        .unwrap();
        assert_eq!(args.load.n_ctx, DEFAULT_JOSHUA_N_CTX);
    }

    #[test]
    fn a_daemons_flags_are_checked_but_flags_a_newer_joshua_may_know_pass() {
        let flag = |name: &str, value: &str| JoshuaFlag {
            name: name.into(),
            values: vec![value.into()],
        };
        let daemon = |flags: Vec<JoshuaFlag>| {
            let mut config = config(
                0,
                JoshuaServeOptions {
                    flags: Some(flags),
                    ..Default::default()
                },
            );
            config.embedded = false;
            check_daemon(&config)
        };
        assert!(matches!(
            daemon(vec![flag("mirostat", "3")]),
            Err(EmbeddedError::Flags(_))
        ));
        assert!(daemon(vec![flag("mirostat", "2")]).is_ok());
        assert!(daemon(vec![flag("from-a-newer-joshua", "1")]).is_ok());
        // `--mlock-hot-weights` may come from the daemon's environment.
        assert!(daemon(vec![flag("mlock-weight-budget", "1024")]).is_ok());
        assert!(matches!(
            daemon(vec![flag("mlock-weight-budget", "0")]),
            Err(EmbeddedError::Flags(_))
        ));
    }

    #[test]
    fn an_isolated_npu_plugin_needs_the_helper_an_embedded_engine_lacks() {
        let flags = |in_process: bool| {
            let mut flags = vec![JoshuaFlag {
                name: "npu-plugin".into(),
                values: vec!["/opt/vendor/libnpu.so".into()],
            }];
            if in_process {
                flags.push(JoshuaFlag {
                    name: "npu-in-process".into(),
                    values: Vec::new(),
                });
            }
            config(
                0,
                JoshuaServeOptions {
                    flags: Some(flags),
                    ..Default::default()
                },
            )
        };
        // The test binary has no joshua-npu-shim beside it.
        if std::env::var_os("JOSHUA_NPU_SHIM").is_none() {
            assert!(matches!(
                check(&flags(false)),
                Err(EmbeddedError::NpuShim { .. })
            ));
        }
        assert!(check(&flags(true)).is_ok());
    }

    #[test]
    fn check_refuses_what_an_embedded_server_cannot_run() {
        let refused = |options: JoshuaServeOptions| check(&config(0, options)).unwrap_err();
        assert!(matches!(
            refused(JoshuaServeOptions {
                device: Some("tpu".into()),
                ..Default::default()
            }),
            EmbeddedError::Flags(_)
        ));
        // An accelerator this build was not compiled with is refused by name.
        if !gpu_backends().contains(&JoshuaBackend::Cuda) {
            assert!(matches!(
                refused(JoshuaServeOptions {
                    device: Some("cuda".into()),
                    ..Default::default()
                }),
                EmbeddedError::DeviceNotBuilt { .. }
            ));
        }
        assert!(matches!(
            refused(JoshuaServeOptions {
                expert_placement: Some("disk".into()),
                ..Default::default()
            }),
            EmbeddedError::Flags(_)
        ));
        assert!(matches!(
            refused(JoshuaServeOptions {
                tool_call_parser: Some("no-such-parser".into()),
                ..Default::default()
            }),
            EmbeddedError::Flags(_)
        ));
        assert!(matches!(
            refused(JoshuaServeOptions {
                workers: vec!["10.0.0.2:9000".into()],
                ..Default::default()
            }),
            EmbeddedError::WorkersUnsupported
        ));
        for flag in [
            JoshuaFlag {
                name: "no-such-flag".into(),
                values: Vec::new(),
            },
            JoshuaFlag {
                name: "prefix-cache-mib".into(),
                values: vec!["lots".into()],
            },
        ] {
            let err = refused(JoshuaServeOptions {
                flags: Some(vec![flag]),
                ..Default::default()
            });
            assert!(matches!(err, EmbeddedError::Flags(_)), "{err:?}");
            assert_eq!(err.kind(), a206_core::ErrorKind::InvalidRequest);
        }
        check(&config(0, JoshuaServeOptions::default())).unwrap();
    }

    #[test]
    fn the_catalog_lists_every_serve_flag_and_the_features_built_in() {
        let catalog = option_catalog();
        assert!(!catalog.version.is_empty());
        let option = |name: &str| catalog.options.iter().find(|o| o.name == name);
        assert_eq!(option("n-ctx").unwrap().kind, JoshuaValueKind::Value);
        assert_eq!(option("mmap").unwrap().kind, JoshuaValueKind::Switch);
        assert!(option("temp").is_some());
        assert!(option("worker").is_some(), "distributed is built in");
        let enabled = |name: &str| {
            catalog
                .features
                .iter()
                .find(|f| f.name == name)
                .unwrap()
                .enabled
        };
        for feature in ["pull", "tls", "distributed", "vulkan", "sycl"] {
            assert!(enabled(feature), "{feature}");
        }
        assert_eq!(enabled("metal"), cfg!(target_os = "macos"));
        assert_eq!(enabled("opencl"), !cfg!(target_os = "macos"));
        assert_eq!(
            enabled("cuda"),
            cfg!(all(not(target_os = "macos"), feature = "cuda"))
        );
        assert!(gpu_backends().contains(&JoshuaBackend::Vulkan));
    }

    async fn free_port() -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap().port()
    }

    async fn call_json(
        handle: &EmbeddedHandle,
        method: &str,
        uri: &str,
        body: Option<serde_json::Value>,
    ) -> (u16, serde_json::Value) {
        let mut builder = Request::builder().method(method).uri(uri);
        let body = match body {
            Some(value) => {
                builder = builder.header("content-type", "application/json");
                Body::from(serde_json::to_vec(&value).unwrap())
            }
            None => Body::empty(),
        };
        let response = handle.call(builder.body(body).unwrap()).await.unwrap();
        let status = response.status().as_u16();
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        (status, json)
    }

    #[tokio::test]
    async fn the_embedded_server_answers_in_process_without_binding_a_loopback_port() {
        let dir = tempfile::tempdir().unwrap();
        let models = dir.path().join("models");
        let port = free_port().await;
        // Holding the configured port must not block an embedded server, because
        // internal dispatch runs in-process with zero TCP listeners.
        let held = tokio::net::TcpListener::bind(("127.0.0.1", port))
            .await
            .unwrap();
        let server = EmbeddedServer::start(&config(port, JoshuaServeOptions::default()), &models)
            .await
            .unwrap();
        assert!(server.is_alive());
        let handle = server.handle();

        // An empty model directory is a valid, empty inventory, and status
        // reports the embedded engine's own version.
        let (status, models_body) = call_json(&handle, "GET", "/v1/models", None).await;
        assert_eq!(status, 200);
        assert_eq!(models_body["object"], "list");
        assert_eq!(models_body["data"], serde_json::json!([]));

        let (status, status_body) = call_json(&handle, "GET", "/status", None).await;
        assert_eq!(status, 200);
        assert!(status_body["version"].is_string());

        // Loading a model the directory does not hold is a typed 404, not a
        // crash of the embedded server.
        let missing = format!("missing-{}", Id::new_v4().simple());
        let (status, _) = call_json(
            &handle,
            "POST",
            "/v1/models/load",
            Some(serde_json::json!({ "model": missing })),
        )
        .await;
        assert_eq!(status, 404);

        // Stopping cancels the in-process handle so later calls fail fast.
        server.stop().await;
        assert!(!handle.is_alive());
        let err = handle
            .call(
                Request::builder()
                    .uri("/v1/models")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, EmbeddedDispatchError::Stopped));
        drop(held);
    }

    /// Lets through one key, and reports the vault locked for another.
    struct Fixed;
    impl crate::KeyCheck for Fixed {
        fn check(
            &self,
            presented: zeroize::Zeroizing<String>,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::KeyVerdict> + Send>>
        {
            let verdict = match presented.as_str() {
                "right" => crate::KeyVerdict::Accepted,
                "locked" => crate::KeyVerdict::Unavailable,
                _ => crate::KeyVerdict::Refused,
            };
            Box::pin(async move { verdict })
        }
    }

    #[tokio::test]
    async fn an_exposed_router_serves_only_its_apis_and_only_to_the_right_key() {
        use a206_core::JoshuaApi;
        let dir = tempfile::tempdir().unwrap();
        let port = free_port().await;
        let mut server = EmbeddedServer::start(
            &config(port, JoshuaServeOptions::default()),
            &dir.path().join("models"),
        )
        .await
        .unwrap();
        let exposed = server
            .expose(
                "127.0.0.1:0".parse().unwrap(),
                None,
                &[JoshuaApi::OpenAi],
                std::sync::Arc::new(Fixed),
            )
            .await
            .unwrap();
        assert_eq!(server.exposed_addr(), Some(exposed));
        let base = format!("http://{exposed}");
        let http = reqwest::Client::new();
        let get = |path: &str, key: Option<&str>| {
            let request = http.get(format!("{base}{path}"));
            let request = match key {
                Some(key) => request.bearer_auth(key),
                None => request,
            };
            async move { request.send().await.unwrap().status().as_u16() }
        };
        assert_eq!(get("/v1/models", None).await, 401);
        assert_eq!(get("/v1/models", Some("wrong")).await, 401);
        assert_eq!(get("/v1/models", Some("locked")).await, 503);
        assert_eq!(get("/v1/models", Some("right")).await, 200);
        let anthropic_header = http
            .get(format!("{base}/v1/models"))
            .header("x-api-key", "right")
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(anthropic_header.as_u16(), 200);
        // Families left out are not there, even with the right key, and an
        // unknown route reveals nothing without one.
        assert_eq!(get("/api/tags", Some("right")).await, 404);
        assert_eq!(get("/status", Some("right")).await, 404);
        assert_eq!(get("/api/tags", None).await, 401);
        // The gateway's own in-process handle still reaches every Joshua route.
        let handle = server.handle();
        let (status, _) = call_json(&handle, "GET", "/api/tags", None).await;
        assert_eq!(status, 200);
        // Stopping the server ends the outside listener too.
        server.stop().await;
        assert!(tokio::net::TcpListener::bind(exposed).await.is_ok());
    }
}
