//! CLI glue for `agent206 localharness` (`INT-019`).
use a206_localharness::{bridge::BridgeConfig, ensure_unsealed, stdio, validate_loopback, ws};
use a206_runtime::client::Client;
use clap::Args;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::Path;

#[derive(Debug, Clone, Args)]
pub struct LocalHarnessArgs {
    /// Serve the local harness `protojson` bridge over stdin/stdout (4-byte LE
    /// length-prefixed or newline-delimited frames; default transport).
    #[arg(long, conflicts_with = "ws_loopback")]
    pub stdio: bool,
    /// Serve the local harness `protojson` bridge over a loopback-only
    /// WebSocket (`127.0.0.1` or `[::1]`) authenticated with a per-session
    /// random bearer token. Defaults to `127.0.0.1:0` (ephemeral port).
    #[arg(
        long,
        value_name = "ADDR",
        num_args = 0..=1,
        default_missing_value = "127.0.0.1:0",
        conflicts_with = "stdio"
    )]
    pub ws_loopback: Option<SocketAddr>,
}

/// Validate security boundaries before launching or attaching to a gateway.
pub fn preflight(root: &Path, args: &LocalHarnessArgs) -> anyhow::Result<()> {
    ensure_unsealed(root)?;
    if let Some(addr) = args.ws_loopback {
        validate_loopback(addr)?;
    }
    Ok(())
}

/// Serve the local harness bridge against `client`.
pub async fn run(root: &Path, client: Client, args: LocalHarnessArgs) -> anyhow::Result<()> {
    preflight(root, &args)?;
    let config = BridgeConfig::default();
    match args.ws_loopback {
        Some(addr) => {
            let server = ws::BoundWsServer::bind(root, addr, client, config).await?;
            let handshake = server.handshake();
            let line = serde_json::to_string(&handshake)?;
            let mut stdout = std::io::stdout().lock();
            writeln!(stdout, "{line}")?;
            stdout.flush()?;
            drop(stdout);
            server.serve().await?;
            Ok(())
        }
        None => {
            stdio::serve_stdio(root, client, config).await?;
            Ok(())
        }
    }
}
