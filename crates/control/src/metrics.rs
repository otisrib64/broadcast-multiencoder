//! Prometheus text exposition (version 0.0.4): one contiguous block per metric family.
//!
//! Renders telemetry from the latest `ProgramSummary` snapshots served at `/metrics`.
//! Live series vanish while an engine is unreachable so scrapers never graph stale values;
//! only `bme_engine_up`, `bme_alarm_active`, and configured destination bitrates remain.

use std::fmt::Write;

use bme_core::{DestinationState, DestinationStatus, EngineStatus, IngestHealth, SrtLinkStatus};

use crate::{EngineLink, ProgramAlarm, ProgramSummary};

/// Renders every program in Prometheus text format 0.0.4.
///
/// Live series disappear while an engine is unreachable instead of freezing at their last
/// value; alert on `bme_engine_up == 0`. SRT link metrics are gauges because they reset on
/// every connection. Float fields are rounded/clamped to `u64` (dropping sign on
/// `bme_input_av_offset_ms`); `audio_peak_dbfs`, `recovery.*`, `srt.latency_ms`, and
/// `srt.packets_retransmitted` are not exported here.
pub fn render_prometheus(programs: &[ProgramSummary]) -> String {
    let mut out = String::with_capacity(8192);
    let up = programs
        .iter()
        .map(|p| Sample {
            labels: program_label(p),
            value: u64::from(online(p).is_some()),
        })
        .collect();
    family(
        &mut out,
        "bme_engine_up",
        "gauge",
        "1 when the program's engine answers.",
        up,
    );
    for (name, kind, help, value) in PROGRAM_METRICS {
        let samples = programs
            .iter()
            .filter_map(|p| {
                online(p).and_then(value).map(|value| Sample {
                    labels: program_label(p),
                    value,
                })
            })
            .collect();
        family(&mut out, name, kind, help, samples);
    }
    family(
        &mut out,
        "bme_alarm_active",
        "gauge",
        "1 for each alarm that is active now.",
        active_alarms(programs),
    );
    render_configured_bitrates(&mut out, programs);

    let destinations = live_destinations(programs);
    let states = destinations
        .iter()
        .flat_map(|(labels, d)| {
            DESTINATION_STATES.map(|state| Sample {
                labels: format!("{labels},state=\"{state}\""),
                value: u64::from(state == state_name(&d.state)),
            })
        })
        .collect();
    family(
        &mut out,
        "bme_destination_state",
        "gauge",
        "1 for the current destination state, 0 otherwise.",
        states,
    );
    for (name, help, value) in DESTINATION_COUNTERS {
        let samples = destinations
            .iter()
            .map(|(labels, d)| Sample {
                labels: labels.clone(),
                value: value(d),
            })
            .collect();
        family(&mut out, name, "counter", help, samples);
    }
    for (name, help, value) in DESTINATION_LINKS {
        let samples = destinations
            .iter()
            .filter_map(|(labels, d)| {
                d.srt.as_ref().map(|link| Sample {
                    labels: labels.clone(),
                    value: value(link),
                })
            })
            .collect();
        family(&mut out, name, "gauge", help, samples);
    }
    out
}

const DESTINATION_STATES: [&str; 5] = [
    "stopped",
    "connecting",
    "streaming",
    "reconnecting",
    "stopping",
];

fn state_name(state: &DestinationState) -> &'static str {
    match state {
        DestinationState::Stopped => "stopped",
        DestinationState::Connecting => "connecting",
        DestinationState::Streaming => "streaming",
        DestinationState::Reconnecting { .. } => "reconnecting",
        DestinationState::Stopping => "stopping",
    }
}

/// Escapes `\`, `"`, and newlines as required by the Prometheus text exposition format.
fn escape_label(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

struct Sample {
    labels: String,
    value: u64,
}

fn family(out: &mut String, name: &str, kind: &str, help: &str, samples: Vec<Sample>) {
    let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} {kind}");
    for Sample { labels, value } in samples {
        let _ = writeln!(out, "{name}{{{labels}}} {value}");
    }
}

fn online(program: &ProgramSummary) -> Option<&EngineStatus> {
    match &program.engine {
        EngineLink::Online { status } => Some(status),
        EngineLink::NotConfigured | EngineLink::Unreachable { .. } => None,
    }
}

fn program_label(program: &ProgramSummary) -> String {
    format!("program=\"{}\"", escape_label(&program.id))
}

type ProgramMetric = (
    &'static str,
    &'static str,
    &'static str,
    fn(&EngineStatus) -> Option<u64>,
);

/// Per-program metrics emitted only when `EngineLink::Online`.
///
/// Broadcast terms used across this table:
/// - Access unit: one coded video frame or one coded audio block (1024 samples / 21.33 ms).
/// - Ingest locked: video arrived < 500 ms ago, mapped tracks delivered within 1 s (coded
///   silence counts), and no format, scan-type, or unsupported-PID error is active.
/// - Output buffer / swing: post-encode delay smoothing delivery; swing is the widest
///   per-stream arrival margin spread over the last 30–60 s (after 5 s warm-up) before it.
/// - Slate / freeze: fallback still image or held frame aired after input loss.
/// - AV offset: sound-vs-picture shift added by the engine (`.abs()` drops sign here).
/// - Jitter: Program Clock Reference (PCR) arrival-delay spread (max minus min) over 1 s.
/// - SRT / RTT: UDP transport with packet retransmission and its round-trip time.
/// - Resident memory: physical RAM pages (RSS) held by the engine process.
const PROGRAM_METRICS: [ProgramMetric; 28] = [
    (
        "bme_engine_uptime_ms",
        "gauge",
        "Milliseconds since the engine process started.",
        |s| Some(s.uptime_ms),
    ),
    (
        "bme_program_ingest_locked",
        "gauge",
        "1 when the ingest signal is locked.",
        |s| Some(u64::from(s.ingest_health == IngestHealth::Locked)),
    ),
    (
        "bme_program_video_delay_ms",
        "gauge",
        "Applied video delay.",
        |s| Some(u64::from(s.delays.video_ms)),
    ),
    (
        "bme_program_audio_delay_ms",
        "gauge",
        "Applied audio delay.",
        |s| Some(u64::from(s.delays.audio_ms)),
    ),
    (
        "bme_output_buffer_holding_ms",
        "gauge",
        "How long pictures wait in the output buffer right now; 0 while it is off.",
        |s| Some(s.output_buffer.holding_ms.max(0.0).round() as u64),
    ),
    (
        "bme_output_swing_ms",
        "gauge",
        "How uneven the encoder delivered in the last minute, before the output buffer.",
        |s| Some(s.output_buffer.swing_ms.round() as u64),
    ),
    (
        "bme_output_late_units_total",
        "counter",
        "Units that left late because the output buffer was too short.",
        |s| Some(s.output_buffer.late_units_total),
    ),
    (
        "bme_input_last_frame_age_ms",
        "gauge",
        "Milliseconds since the last ingest frame; absent until the first one.",
        |s| s.liveness.input_last_frame_age_ms,
    ),
    (
        "bme_encoded_last_packet_age_ms",
        "gauge",
        "Milliseconds since the last encoded packet; absent until the first one.",
        |s| s.liveness.encoded_last_packet_age_ms,
    ),
    (
        "bme_contingency_slate_active",
        "gauge",
        "1 when the contingency slate is on air.",
        |s| Some(u64::from(s.liveness.contingency_slate_active)),
    ),
    (
        "bme_ingest_sessions_total",
        "counter",
        "Ingest sessions opened.",
        |s| Some(s.liveness.ingest_sessions_total),
    ),
    (
        "bme_ingest_frames_dropped_total",
        "counter",
        "Ingest frames that arrived too late for the program.",
        |s| Some(s.liveness.ingest_frames_dropped_total),
    ),
    (
        "bme_ingest_audio_late_total",
        "counter",
        "Blocks of input sound that arrived too late for the program.",
        |s| Some(s.liveness.ingest_audio_late_total),
    ),
    (
        "bme_input_sync_level",
        "gauge",
        "0 steady, 1 attention, 2 alert.",
        |s| Some(s.input_sync.level as u64),
    ),
    (
        "bme_input_av_offset_ms",
        "gauge",
        "Distance between sound and picture added by the engine, without the configured delays.",
        |s| Some(s.input_sync.av_offset_ms.abs().round() as u64),
    ),
    (
        "bme_input_jitter_ms",
        "gauge",
        "Difference between the earliest and the latest arrival of the last second.",
        |s| Some(s.input_sync.jitter_ms.round() as u64),
    ),
    (
        "bme_input_clock_jumps_total",
        "counter",
        "Timing corrections too large to spread over time.",
        |s| Some(s.input_sync.clock_jumps_total),
    ),
    (
        "bme_input_frames_skipped_total",
        "counter",
        "Frames skipped to follow the clock of the sender.",
        |s| Some(s.input_sync.frames_skipped_total),
    ),
    (
        "bme_input_frames_repeated_total",
        "counter",
        "Frames shown twice to follow the clock of the sender.",
        |s| Some(s.input_sync.frames_repeated_total),
    ),
    (
        "bme_input_srt_rtt_ms",
        "gauge",
        "Round trip time of the SRT input; absent while nobody sends.",
        |s| s.input_srt.map(|link| link.rtt_ms.round() as u64),
    ),
    (
        "bme_input_srt_packets_lost",
        "gauge",
        "Packets lost and asked for again since the sender connected.",
        |s| s.input_srt.map(|link| link.packets_lost),
    ),
    (
        "bme_input_srt_packets_dropped",
        "gauge",
        "Packets given up as too late since the sender connected.",
        |s| s.input_srt.map(|link| link.packets_dropped),
    ),
    (
        "bme_audio_encoder_drops_total",
        "counter",
        "Audio blocks dropped before AAC encoding.",
        |s| Some(s.liveness.audio_encoder_drops_total),
    ),
    (
        "bme_contingency_freeze_active",
        "gauge",
        "Holding a picture after input loss.",
        |s| Some(u64::from(s.liveness.contingency_freeze_active)),
    ),
    (
        "bme_audio_clipped_samples_total",
        "counter",
        "Samples clipped by a destination mix.",
        |s| Some(s.liveness.audio_clipped_samples_total),
    ),
    (
        "bme_process_open_fds",
        "gauge",
        "Open file descriptors in the engine process.",
        |s| Some(s.liveness.process_open_fds),
    ),
    (
        "bme_process_resident_memory_bytes",
        "gauge",
        "Resident memory of the engine process.",
        |s| Some(s.liveness.process_rss_bytes),
    ),
    (
        "bme_program_destinations_streaming",
        "gauge",
        "Destinations currently streaming.",
        |s| {
            let streaming = |d: &&DestinationStatus| d.state == DestinationState::Streaming;
            Some(s.destinations.iter().filter(streaming).count() as u64)
        },
    ),
];

type DestinationMetric = (&'static str, &'static str, fn(&DestinationStatus) -> u64);

/// Cumulative per-destination counters; none reset on reconnect.
///
/// `bme_destination_dropped_units_total` counts access units dropped while congested (whole
/// GOP tails only), awaiting a first keyframe, on pre-keyframe RTMP audio of rebased sessions,
/// or on refusals by the muxer adapter.
const DESTINATION_COUNTERS: [DestinationMetric; 3] = [
    (
        "bme_destination_bytes_sent_total",
        "Bytes sent by the destination sink; survives reconnections.",
        |d| d.bytes_sent_total,
    ),
    (
        "bme_destination_failures_total",
        "Failed or broken destination sessions.",
        |d| d.failures_total,
    ),
    (
        "bme_destination_dropped_units_total",
        "Access units discarded while the destination was congested or waiting for a keyframe.",
        |d| d.dropped_units_total,
    ),
];

type LinkMetric = (&'static str, &'static str, fn(&SrtLinkStatus) -> u64);

/// Per-SRT-destination link gauges; absent for RTMP or while no receiver is connected.
const DESTINATION_LINKS: [LinkMetric; 3] = [
    (
        "bme_destination_srt_rtt_ms",
        "Round trip time of an SRT destination; absent while nothing is connected.",
        |link| link.rtt_ms.round() as u64,
    ),
    (
        "bme_destination_srt_packets_lost",
        "Packets the receiver asked for again since it connected.",
        |link| link.packets_lost,
    ),
    (
        "bme_destination_srt_packets_dropped",
        "Packets given up as too late since the receiver connected.",
        |link| link.packets_dropped,
    ),
];

fn active_alarms(programs: &[ProgramSummary]) -> Vec<Sample> {
    let alarms = programs.iter().flat_map(ProgramSummary::alarms);
    let samples = alarms.map(|ProgramAlarm { program, alarm }| Sample {
        labels: format!(
            "program=\"{}\",alarm=\"{}\",severity=\"{}\",destination=\"{}\"",
            escape_label(&program),
            alarm.code.as_str(),
            alarm.severity.as_str(),
            escape_label(alarm.destination.as_deref().unwrap_or(""))
        ),
        value: 1,
    });
    samples.collect()
}

fn live_destinations(programs: &[ProgramSummary]) -> Vec<(String, &DestinationStatus)> {
    programs
        .iter()
        .filter_map(|p| online(p).map(|status| (program_label(p), status)))
        .flat_map(|(label, status)| {
            status.destinations.iter().map(move |d| {
                let labels = format!("{label},destination=\"{}\"", escape_label(&d.id));
                (labels, d)
            })
        })
        .collect()
}

fn render_configured_bitrates(out: &mut String, programs: &[ProgramSummary]) {
    let configured = |value: fn(&crate::DestinationSummary) -> Option<u32>| {
        programs
            .iter()
            .flat_map(|p| p.destinations.iter().map(move |d| (program_label(p), d)))
            .filter_map(|(label, d)| {
                let id = escape_label(&d.id);
                value(d).map(|kbps| Sample {
                    labels: format!("{label},destination=\"{id}\",protocol=\"{}\"", d.protocol),
                    value: u64::from(kbps),
                })
            })
            .collect()
    };
    family(
        out,
        "bme_destination_video_bitrate_kbps",
        "gauge",
        "Configured elementary video bitrate.",
        configured(|d| Some(d.video_bitrate_kbps)),
    );
    family(
        out,
        "bme_destination_transport_bitrate_kbps",
        "gauge",
        "Configured MPEG-TS CBR muxrate; absent when unset.",
        configured(|d| d.transport_bitrate_kbps),
    );
}
