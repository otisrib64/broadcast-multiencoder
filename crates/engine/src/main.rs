use std::env;
use std::process::ExitCode;

use bme_core::{validate_delays, AudioBusSpec, ProgramConfig};
use serde_json::json;

fn print_usage() {
    eprintln!("Usage: bme-engine <validate|plan> <config.yaml>");
}

fn summarize_plan(cfg: &ProgramConfig) -> serde_json::Value {
    let audio = AudioBusSpec::discrete(cfg.declared_channel_count());
    let delay_plan = validate_delays(cfg.delays).expect("validated config always has valid delays");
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
                "transport_bitrate_kbps": d.transport_bitrate_kbps,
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
        "delays": delay_plan,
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
                    "channels": cfg.declared_channel_count(),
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

    #[test]
    fn summarizes_8ch_cbr_baseline_with_delays_and_separate_transport_bitrate() {
        let cfg = ProgramConfig::from_yaml_str(include_str!(
            "../../../config/examples/program-4x-8ch-cbr.yaml"
        ))
        .expect("valid 8ch CBR config");
        let summary = summarize_plan(&cfg);
        assert_eq!(summary["audio_bus"]["channel_count"], 8);
        assert_eq!(summary["delays"]["audio_ms"], 40);
        assert_eq!(summary["delays"]["net_av_offset_ms"], 40);
        assert_eq!(summary["destinations"][1]["video_bitrate_kbps"], 6000);
        assert_eq!(summary["destinations"][1]["audio_bitrate_kbps"], 768);
        assert_eq!(summary["destinations"][1]["transport_bitrate_kbps"], 8000);
    }
}
