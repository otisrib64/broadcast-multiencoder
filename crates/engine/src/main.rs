use std::env;
use std::process::ExitCode;

use bme_core::{AudioBusSpec, ProgramConfig};
use serde_json::json;

fn print_usage() {
    eprintln!("Usage: bme-engine <validate|plan> <config.yaml>");
}

fn summarize_plan(cfg: &ProgramConfig) -> serde_json::Value {
    let discrete_channels = cfg.channels.keys().copied().max().unwrap_or(2).max(2);
    let audio = AudioBusSpec::discrete(discrete_channels);
    let profiles: Vec<&str> = cfg.video_profiles.keys().map(String::as_str).collect();
    let destinations: Vec<serde_json::Value> = cfg
        .destinations
        .iter()
        .map(|d| {
            json!({
                "id": d.id,
                "protocol": d.protocol,
                "video_profile": d.video_profile,
                "url_env": d.url_env,
                "isolated_pipeline": true,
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
        "video_profiles": profiles,
        "audio_bus": audio,
        "destinations": destinations,
    })
}

fn run(args: &[String]) -> Result<(), String> {
    if args.len() != 3 {
        print_usage();
        return Err("expected subcommand and config path".to_string());
    }
    let cmd = args[1].as_str();
    let path = args[2].as_str();
    let cfg = ProgramConfig::from_file(path).map_err(|e| e.to_string())?;

    match cmd {
        "validate" => {
            println!(
                "{}",
                json!({
                    "level": "INFO",
                    "operation": "config_validate",
                    "status": "ok",
                    "program_id": cfg.program.id,
                    "destinations": cfg.destinations.len(),
                })
            );
            Ok(())
        }
        "plan" => {
            println!(
                "{}",
                serde_json::to_string_pretty(&summarize_plan(&cfg))
                    .map_err(|e| format!("serialize plan: {e}"))?
            );
            Ok(())
        }
        other => {
            print_usage();
            Err(format!("unknown subcommand '{other}'"))
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!(
                "{}",
                json!({
                    "level": "ERROR",
                    "operation": "bme_engine",
                    "error": bme_core::redact_secrets(&msg),
                })
            );
            ExitCode::FAILURE
        }
    }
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
        assert_eq!(summary["audio_bus"]["unpositioned_mask"], true);
        assert_eq!(summary["destinations"].as_array().map(Vec::len), Some(3));
    }
}
