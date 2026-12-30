//! Start the control API and its background pollers. Each engine ID needs
//! a local config, even when the engine is offline. Binding beyond loopback
//! requires `BME_API_TOKEN`, also sent to engines.

use std::env;
use std::net::SocketAddr;
use std::process::ExitCode;

use anyhow::{anyhow, bail, Context, Result};
use bme_control::{build_router, ControlStore, EngineClient};
use bme_core::{redact_secrets, ProgramConfig};
use bme_service::{check_exposure, flush_logs, log_event, shutdown_signal, ApiToken, Level};
use serde_json::json;
use tokio::net::TcpListener;

const USAGE: &str = "Usage:
  bme-control [--bind 127.0.0.1:8080] --config <program.yaml>... --engine <program-id>=http://host:port...

  BME_API_TOKEN is required to bind beyond loopback and is also presented to the engines";
const DEFAULT_BIND: &str = "127.0.0.1:8080";

struct CliArgs {
    bind: SocketAddr,
    config_paths: Vec<String>,
    engines: Vec<(String, String)>,
}

fn parse_args(args: &[String]) -> Result<CliArgs> {
    let mut cli = CliArgs {
        bind: DEFAULT_BIND.parse()?,
        config_paths: Vec::new(),
        engines: Vec::new(),
    };
    let mut rest = args.iter();
    while let Some(flag) = rest.next() {
        let value = rest
            .next()
            .with_context(|| format!("unknown argument or missing value: '{flag}'\n{USAGE}"))?;
        match flag.as_str() {
            "--bind" => {
                cli.bind = value
                    .parse()
                    .with_context(|| format!("invalid --bind '{value}'"))?;
            }
            "--config" => cli.config_paths.push(value.clone()),
            "--engine" => {
                let (id, url) = value
                    .split_once('=')
                    .with_context(|| format!("--engine '{value}' must be <program-id>=<url>"))?;
                cli.engines.push((id.to_string(), url.to_string()));
            }
            other => bail!("unknown argument '{other}'\n{USAGE}"),
        }
    }
    Ok(cli)
}

/// Loads program configs (for static names, channel counts, bitrates, and local destination
/// checks), builds engine clients, and validates that wiring is unambiguous.
fn build_store(cli: &CliArgs, token: Option<&ApiToken>) -> Result<ControlStore> {
    let configs = cli
        .config_paths
        .iter()
        .map(|path| ProgramConfig::from_file(path).with_context(|| format!("load {path}")))
        .collect::<Result<Vec<_>>>()?;
    let clients = cli
        .engines
        .iter()
        .map(|(id, url)| EngineClient::new(id, url, token.cloned()).map_err(|e| anyhow!(e)))
        .collect::<Result<Vec<_>>>()?;
    ControlStore::new(&configs, clients).map_err(|e| anyhow!(e))
}

async fn serve(args: &[String]) -> Result<()> {
    let cli = parse_args(args)?;
    let token = ApiToken::from_env().map_err(|e| anyhow!(e))?;
    check_exposure(cli.bind, token.as_ref()).map_err(|e| anyhow!(e))?;
    let store = build_store(&cli, token.as_ref())?;
    let listener = TcpListener::bind(cli.bind)
        .await
        .with_context(|| format!("bind control API on {}", cli.bind))?;
    // Poller tasks run detached and are aborted automatically when the runtime exits.
    store.spawn_pollers();
    log_event(
        Level::Info,
        "control_started",
        json!({
            "address": cli.bind.to_string(),
            "programs": cli.config_paths.len(),
            "engines": cli.engines.len(),
        }),
    );
    // Do not wait for long-lived WebSocket and SSE clients to disconnect at shutdown.
    tokio::select! {
        result = async { axum::serve(listener, build_router(store, token)).await } => {
            result.context("control API")?;
        }
        () = shutdown_signal() => {}
    }
    log_event(Level::Info, "control_stopped", json!({}));
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if matches!(args.first().map(String::as_str), Some("--help" | "-h")) {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let code = match serve(&args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let error = redact_secrets(&format!("{err:#}"));
            log_event(Level::Error, "bme_control", json!({ "error": error }));
            ExitCode::FAILURE
        }
    };
    // Wait up to 1 s for queued background log writes (skipped if the 1024-line queue is full).
    flush_logs();
    code
}
