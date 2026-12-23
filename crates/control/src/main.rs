use std::env;
use std::net::SocketAddr;
use std::process::ExitCode;

use bme_control::{build_router, ControlStore};
use bme_core::ProgramConfig;
use serde_json::json;
use tokio::net::TcpListener;

struct CliArgs {
    bind: SocketAddr,
    config_paths: Vec<String>,
}

fn parse_args(args: &[String]) -> Result<CliArgs, String> {
    let mut bind: SocketAddr = "127.0.0.1:8080"
        .parse()
        .expect("valid default loopback bind address");
    let mut config_paths = Vec::new();
    let mut idx = 1;

    while idx < args.len() {
        match args[idx].as_str() {
            "--bind" => {
                let raw = args
                    .get(idx + 1)
                    .ok_or_else(|| "missing value for --bind".to_string())?;
                bind = raw
                    .parse()
                    .map_err(|e| format!("invalid --bind '{raw}': {e}"))?;
                idx += 2;
            }
            "--config" => {
                let raw = args
                    .get(idx + 1)
                    .ok_or_else(|| "missing value for --config".to_string())?;
                config_paths.push(raw.clone());
                idx += 2;
            }
            "--help" | "-h" => {
                println!("Usage: bme-control [--bind 127.0.0.1:8080] [--config program.yaml]...");
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument '{other}'")),
        }
    }

    Ok(CliArgs { bind, config_paths })
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let raw_args: Vec<String> = env::args().collect();
    let cli = match parse_args(&raw_args) {
        Ok(parsed) => parsed,
        Err(err) => {
            eprintln!(
                "{}",
                json!({ "level": "ERROR", "operation": "cli_parse", "error": err })
            );
            return ExitCode::FAILURE;
        }
    };

    let mut configs = Vec::with_capacity(cli.config_paths.len());
    for path in &cli.config_paths {
        match ProgramConfig::from_file(path) {
            Ok(cfg) => configs.push(cfg),
            Err(err) => {
                eprintln!(
                    "{}",
                    json!({
                        "level": "ERROR",
                        "operation": "load_config",
                        "path": path,
                        "error": bme_core::redact_secrets(&err.to_string()),
                    })
                );
                return ExitCode::FAILURE;
            }
        }
    }

    let store = ControlStore::from_configs(&configs);
    let app = build_router(store);
    let listener = match TcpListener::bind(cli.bind).await {
        Ok(l) => l,
        Err(err) => {
            eprintln!(
                "{}",
                json!({
                    "level": "ERROR",
                    "operation": "bind",
                    "address": cli.bind.to_string(),
                    "error": err.to_string(),
                })
            );
            return ExitCode::FAILURE;
        }
    };

    println!(
        "{}",
        json!({
            "level": "INFO",
            "operation": "control_started",
            "address": cli.bind.to_string(),
            "programs": configs.len(),
        })
    );

    if let Err(err) = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
    {
        eprintln!(
            "{}",
            json!({ "level": "ERROR", "operation": "serve", "error": err.to_string() })
        );
        return ExitCode::FAILURE;
    }

    println!(
        "{}",
        json!({ "level": "INFO", "operation": "control_stopped" })
    );
    ExitCode::SUCCESS
}
