//! Validate, describe or run one program from the command line.
//! In run mode the main thread binds HTTP before starting media. A blocking
//! supervisor watches the program while the runtime handles requests and signals.
//! A watchdog bounds the wait for stuck pipeline teardown.

use std::env;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use bme_core::{redact_secrets, PreviousRun, ProgramConfig, CANONICAL_AUDIO_SAMPLE_RATE_HZ};
use bme_engine::api::router;
use bme_engine::engine::Engine;
use bme_engine::run_record::RunRecord;
use bme_service::{check_exposure, flush_logs, log_event, shutdown_signal, ApiToken, Level};
use serde_json::json;
use tokio::net::TcpListener;

const USAGE: &str = "Usage:
  bme-engine validate <config.yaml>
  bme-engine plan <config.yaml>
  bme-engine run <config.yaml> [--api-bind 127.0.0.1:9100] [--off-air]

  --off-air   start with every destination stopped, waiting for an API command
  BME_API_TOKEN is required to bind the API beyond loopback
  BME_STATE_DIR keeps audio changes and stopped destinations across restarts";
const DEFAULT_API_BIND: &str = "127.0.0.1:9100";
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
/// Beyond the grace period, and within the 10 s that the container runtime waits before it kills.
const RELEASE_LIMIT: Duration = Duration::from_secs(7);
/// After a failure the program is off air until the restart, so there is nothing to wait for.
const RELEASE_LIMIT_AFTER_FAILURE: Duration = Duration::from_secs(2);
/// Longer still for a stop on its way to a slow disk: lost, it would come back on air. The last of
/// the 10 s is for the logs.
const SAVE_LIMIT: Duration = Duration::from_secs(9);
/// Shorter write deadline after a failure, within the container kill timeout.
const SAVE_LIMIT_AFTER_FAILURE: Duration = Duration::from_secs(5);
/// The main thread and the watchdog may both decide to end the process.
static IS_LEAVING: AtomicBool = AtomicBool::new(false);

fn summarize_plan(cfg: &ProgramConfig) -> serde_json::Value {
    let profiles: serde_json::Map<String, serde_json::Value> = cfg
        .video_profiles
        .iter()
        .map(|(name, p)| {
            (
                name.clone(),
                json!({
                    "codec": p.codec,
                    "encoder": p.encoder,
                    "resolution": p.resolution,
                    "fps": p.fps,
                    "interlaced": p.interlaced,
                    "chroma": p.chroma,
                    "rate_control": p.rate_control,
                    "video_bitrate_kbps": p.bitrate_kbps,
                    "vbv_buffer_ms": p.vbv_buffer_ms,
                }),
            )
        })
        .collect();
    let destinations: Vec<serde_json::Value> = cfg
        .destinations
        .iter()
        .map(|d| {
            let video_bitrate_kbps = cfg
                .video_profiles
                .get(&d.video_profile)
                .map_or(0, |p| p.bitrate_kbps);
            json!({
                "id": d.id,
                "protocol": d.protocol,
                "video_profile": d.video_profile,
                "video_bitrate_kbps": video_bitrate_kbps,
                "audio_bitrate_kbps": cfg.destination_audio_bitrate_kbps(d),
                "audio_tracks": cfg.destination_tracks(d).len(),
                "transport_bitrate_kbps": d.transport_bitrate_kbps,
                "url_env": d.url_env,
            })
        })
        .collect();

    json!({
        "program_id": cfg.program.id,
        "program_name": cfg.program.name,
        "ingest": {
            "type": cfg.input.input_type,
            "format": cfg.input.video.format,
            "color": cfg.input.video.color.as_str(),
            "latency_ms": cfg.input.latency_ms,
        },
        "delays": {
            "video_ms": cfg.delays.video_ms,
            "audio_ms": cfg.delays.audio_ms,
            "net_av_offset_ms": cfg.delays.net_av_offset_ms(),
        },
        "output_buffer": cfg.output_buffer,
        "on_restart": cfg.on_restart,
        "video_profiles": profiles,
        "audio_bus": {
            "sample_rate_hz": CANONICAL_AUDIO_SAMPLE_RATE_HZ,
            "channel_count": cfg.declared_channel_count(),
        },
        "destinations": destinations,
    })
}

struct RunOptions {
    api_bind: SocketAddr,
    on_air: bool,
}

fn parse_run_options(args: &[String]) -> Result<RunOptions> {
    let mut options = RunOptions {
        api_bind: DEFAULT_API_BIND.parse()?,
        on_air: true,
    };
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--off-air" => options.on_air = false,
            "--api-bind" => {
                let value = rest.next().context("missing value for --api-bind")?;
                options.api_bind = value
                    .parse()
                    .with_context(|| format!("invalid --api-bind '{value}'"))?;
            }
            other => bail!("unknown option '{other}'\n{USAGE}"),
        }
    }
    Ok(options)
}

fn redacted(err: &anyhow::Error) -> String {
    redact_secrets(&format!("{err:#}"))
}

/// A run that follows a failure is worth attention: nobody asked for it.
fn log_start(cfg: &ProgramConfig, options: &RunOptions, previous_run: &PreviousRun) {
    let level = match previous_run {
        PreviousRun::Unknown | PreviousRun::Clean => Level::Info,
        PreviousRun::Failed { .. } | PreviousRun::Interrupted => Level::Warn,
    };
    log_event(
        level,
        "engine_started",
        json!({
            "program": cfg.program.id,
            "api": options.api_bind.to_string(),
            "previous_run": previous_run,
        }),
    );
}

fn run_program(cfg: &ProgramConfig, options: &RunOptions) -> Result<()> {
    let token = ApiToken::from_env().map_err(|e| anyhow!(e))?;
    check_exposure(options.api_bind, token.as_ref()).map_err(|e| anyhow!(e))?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    // Bind first: a taken port must fail before anything goes on air.
    let listener = runtime
        .block_on(TcpListener::bind(options.api_bind))
        .with_context(|| format!("bind engine API on {}", options.api_bind))?;

    let state_dir = env::var_os("BME_STATE_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from);
    // Mark this run before opening media so an interruption during startup is visible.
    let record = RunRecord::begin(state_dir.as_deref(), &cfg.program.id);
    let engine = Engine::start(
        cfg,
        &|name| env::var(name).ok(),
        state_dir.as_deref(),
        record.previous().clone(),
    )
    .inspect_err(|err| record.end(Some(redacted(err))))?;
    log_start(cfg, options, record.previous());
    if options.on_air {
        engine.go_on_air()?;
    }
    let app = router(engine.clone(), token);
    let supervised = engine.clone();
    let outcome = runtime.block_on(async move {
        let supervisor = tokio::task::spawn_blocking(move || supervised.supervise());
        tokio::select! {
            result = supervisor => result.context("supervisor thread").and_then(|r| r),
            result = async { axum::serve(listener, app).await } => {
                result.context("engine API")
            }
            () = shutdown_signal() => Ok(()),
        }
    });
    // Stop accepting changes before setting the deadline for outstanding writes.
    engine.refuse_commands();
    let save_deadline = Instant::now()
        + if outcome.is_ok() {
            SAVE_LIMIT
        } else {
            SAVE_LIMIT_AFTER_FAILURE
        };
    limit_release_time(&outcome, engine.clone(), save_deadline);
    // Record the supervisor outcome before release can block in a driver.
    record.end(outcome.as_ref().err().map(redacted));
    let is_complete = engine.stop(SHUTDOWN_GRACE);
    runtime.shutdown_timeout(Duration::from_secs(1));
    log_event(
        Level::Info,
        "engine_stopped",
        json!({ "program": cfg.program.id, "is_complete": is_complete }),
    );
    if !is_complete {
        if let Err(err) = &outcome {
            log_event(
                Level::Error,
                "bme_engine",
                json!({ "error": redacted(err) }),
            );
        }
        // Tell the watchdog not to log release_stuck while this thread waits for saves and calls _exit(1).
        IS_LEAVING.store(true, Ordering::SeqCst);
        exit_without_destructors(&engine, save_deadline);
    }
    outcome
}

/// Releasing a pipeline waits for its threads, and one held inside the GPU driver may never return.
/// The process must still end, or nothing would restart it.
fn limit_release_time(outcome: &Result<()>, engine: Arc<Engine>, save_deadline: Instant) {
    let error = outcome.as_ref().err().map(redacted);
    let limit = if error.is_some() {
        RELEASE_LIMIT_AFTER_FAILURE
    } else {
        RELEASE_LIMIT
    };
    thread::spawn(move || {
        thread::sleep(limit);
        if IS_LEAVING.load(Ordering::SeqCst) {
            return;
        }
        log_event(
            Level::Error,
            "release_stuck",
            json!({ "error": error, "limit_ms": limit.as_millis() as u64 }),
        );
        exit_without_destructors(&engine, save_deadline);
    });
}

fn exit_without_destructors(engine: &Engine, save_deadline: Instant) -> ! {
    // Whatever holds the release, what is on its way to a slow disk must arrive.
    while engine.is_saving() && Instant::now() < save_deadline {
        thread::sleep(Duration::from_millis(20));
    }
    flush_logs();
    // SAFETY: ends the process at once. A normal exit would run the destructors of the very
    // libraries that are stuck.
    unsafe { libc::_exit(1) }
}

fn dispatch(args: &[String]) -> Result<()> {
    let [command, path, options @ ..] = args else {
        bail!("expected a subcommand and a config path\n{USAGE}");
    };
    let cfg = ProgramConfig::from_file(path)?;
    match (command.as_str(), options) {
        ("validate", []) => {
            bme_engine::ensure_supported(&cfg)?;
            let summary = json!({
                "operation": "config_validate",
                "status": "ok",
                "program_id": cfg.program.id,
                "channels": cfg.declared_channel_count(),
                "destinations": cfg.destinations.len(),
            });
            println!("{summary}");
            Ok(())
        }
        // Plan summarizes any valid schema without requiring this host's encoder support.
        ("plan", []) => {
            println!("{}", serde_json::to_string_pretty(&summarize_plan(&cfg))?);
            Ok(())
        }
        ("run", options) => run_program(&cfg, &parse_run_options(options)?),
        _ => bail!("unknown subcommand '{command}'\n{USAGE}"),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if matches!(args.first().map(String::as_str), Some("--help" | "-h")) {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let code = match dispatch(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            log_event(
                Level::Error,
                "bme_engine",
                json!({ "error": redacted(&err) }),
            );
            ExitCode::FAILURE
        }
    };
    flush_logs();
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarizes_example_program_without_secrets() {
        let cfg = ProgramConfig::from_yaml_str(include_str!(
            "../../../config/examples/program-example.yaml"
        ))
        .expect("valid example config");
        let summary = summarize_plan(&cfg);
        assert_eq!(summary["program_id"], "pgm1");
        assert_eq!(summary["audio_bus"]["sample_rate_hz"], 48_000);
        assert_eq!(summary["destinations"].as_array().map(Vec::len), Some(3));
    }

    #[test]
    fn summarizes_8ch_cbr_baseline_with_delays_and_separate_transport_bitrate() {
        let yaml = include_str!("../../../config/examples/program-4x-8ch-cbr.yaml").replace(
            "audio_format: aac-4x2",
            "transport_bitrate_kbps: 8000\n    audio_format: aac-4x2",
        );
        let cfg = ProgramConfig::from_yaml_str(&yaml).expect("valid 8ch CBR config");
        let summary = summarize_plan(&cfg);
        assert_eq!(summary["audio_bus"]["channel_count"], 8);
        assert_eq!(summary["delays"]["audio_ms"], 40);
        assert_eq!(summary["delays"]["net_av_offset_ms"], 40);
        assert_eq!(summary["destinations"][1]["video_bitrate_kbps"], 6000);
        assert_eq!(summary["destinations"][1]["audio_bitrate_kbps"], 768);
        assert_eq!(summary["destinations"][1]["transport_bitrate_kbps"], 8000);
    }
}
