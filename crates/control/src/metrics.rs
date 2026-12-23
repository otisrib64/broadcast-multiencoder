use std::fmt::Write;

use bme_core::{DestinationState, IngestHealth};

use crate::ProgramSummary;

const ALL_DESTINATION_STATES: [&str; 5] = [
    "stopped",
    "connecting",
    "streaming",
    "reconnecting",
    "stopping",
];

fn escape_label(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

fn state_name(state: &DestinationState) -> &'static str {
    match state {
        DestinationState::Stopped => "stopped",
        DestinationState::Connecting => "connecting",
        DestinationState::Streaming { .. } => "streaming",
        DestinationState::Reconnecting { .. } => "reconnecting",
        DestinationState::Stopping => "stopping",
    }
}

fn bytes_sent(state: &DestinationState) -> u64 {
    match state {
        DestinationState::Streaming { bytes_sent } => *bytes_sent,
        _ => 0,
    }
}

/// Renders real media-progress liveness and operational metrics in Prometheus format.
pub fn render_prometheus(programs: &[ProgramSummary]) -> String {
    let mut out = String::with_capacity(2048);
    out.push_str("# HELP bme_program_running 1 when program pipeline is started.\n");
    out.push_str("# TYPE bme_program_running gauge\n");
    out.push_str("# HELP bme_program_ingest_locked 1 when ingest signal is locked.\n");
    out.push_str("# TYPE bme_program_ingest_locked gauge\n");
    out.push_str("# HELP bme_program_video_delay_ms Configured video delay in milliseconds.\n");
    out.push_str("# TYPE bme_program_video_delay_ms gauge\n");
    out.push_str("# HELP bme_program_audio_delay_ms Configured audio delay in milliseconds.\n");
    out.push_str("# TYPE bme_program_audio_delay_ms gauge\n");
    out.push_str("# HELP bme_input_last_frame_age_ms Milliseconds since last ingest frame.\n");
    out.push_str("# TYPE bme_input_last_frame_age_ms gauge\n");
    out.push_str("# HELP bme_encoded_last_packet_age_ms Milliseconds since last encoded packet.\n");
    out.push_str("# TYPE bme_encoded_last_packet_age_ms gauge\n");
    out.push_str("# HELP bme_contingency_slate_active 1 when fallback slate is on air.\n");
    out.push_str("# TYPE bme_contingency_slate_active gauge\n");
    out.push_str("# HELP bme_nvenc_active_sessions Active NVENC sessions reported by engine.\n");
    out.push_str("# TYPE bme_nvenc_active_sessions gauge\n");
    out.push_str("# HELP bme_process_open_fds Open file descriptors in engine process.\n");
    out.push_str("# TYPE bme_process_open_fds gauge\n");
    out.push_str(
        "# HELP bme_destination_state 1 for the active destination lifecycle state, 0 otherwise.\n",
    );
    out.push_str("# TYPE bme_destination_state gauge\n");
    out.push_str(
        "# HELP bme_destination_video_bitrate_kbps Elementary video bitrate for destination.\n",
    );
    out.push_str("# TYPE bme_destination_video_bitrate_kbps gauge\n");
    out.push_str("# HELP bme_destination_transport_bitrate_kbps MPEG-TS transport CBR muxrate (0 if unset).\n");
    out.push_str("# TYPE bme_destination_transport_bitrate_kbps gauge\n");
    out.push_str(
        "# HELP bme_destination_bytes_sent_total Bytes proven sent by destination sink.\n",
    );
    out.push_str("# TYPE bme_destination_bytes_sent_total counter\n");

    for prog in programs {
        let p = escape_label(&prog.id);
        let running = u8::from(prog.running);
        let locked = u8::from(matches!(prog.ingest_health, IngestHealth::Locked));
        let slate = u8::from(prog.liveness.contingency_slate_active);
        let _ = writeln!(out, "bme_program_running{{program=\"{p}\"}} {running}");
        let _ = writeln!(out, "bme_program_ingest_locked{{program=\"{p}\"}} {locked}");
        let _ = writeln!(
            out,
            "bme_program_video_delay_ms{{program=\"{p}\"}} {}",
            prog.delays.video_ms
        );
        let _ = writeln!(
            out,
            "bme_program_audio_delay_ms{{program=\"{p}\"}} {}",
            prog.delays.audio_ms
        );
        let _ = writeln!(
            out,
            "bme_input_last_frame_age_ms{{program=\"{p}\"}} {}",
            prog.liveness.input_last_frame_age_ms
        );
        let _ = writeln!(
            out,
            "bme_encoded_last_packet_age_ms{{program=\"{p}\"}} {}",
            prog.liveness.encoded_last_packet_age_ms
        );
        let _ = writeln!(
            out,
            "bme_contingency_slate_active{{program=\"{p}\"}} {slate}"
        );
        let _ = writeln!(
            out,
            "bme_nvenc_active_sessions{{program=\"{p}\"}} {}",
            prog.liveness.nvenc_active_sessions
        );
        let _ = writeln!(
            out,
            "bme_process_open_fds{{program=\"{p}\"}} {}",
            prog.liveness.process_open_fds
        );

        for dest in &prog.destinations {
            let d = escape_label(&dest.id);
            let proto = escape_label(&dest.protocol);
            let active = state_name(&dest.state);
            for candidate in ALL_DESTINATION_STATES {
                let flag = u8::from(candidate == active);
                let _ = writeln!(
                    out,
                    "bme_destination_state{{program=\"{p}\",destination=\"{d}\",protocol=\"{proto}\",state=\"{candidate}\"}} {flag}"
                );
            }
            let _ = writeln!(
                out,
                "bme_destination_video_bitrate_kbps{{program=\"{p}\",destination=\"{d}\"}} {}",
                dest.video_bitrate_kbps
            );
            let _ = writeln!(
                out,
                "bme_destination_transport_bitrate_kbps{{program=\"{p}\",destination=\"{d}\"}} {}",
                dest.transport_bitrate_kbps.unwrap_or(0)
            );
            let _ = writeln!(
                out,
                "bme_destination_bytes_sent_total{{program=\"{p}\",destination=\"{d}\"}} {}",
                bytes_sent(&dest.state)
            );
        }
    }
    out
}
