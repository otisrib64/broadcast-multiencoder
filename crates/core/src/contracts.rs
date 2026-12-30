//! Wire contract between `bme-engine` (source of truth) and `bme-control`.
//!
//! Defines the JSON types exchanged on `GET /v1/status` and `POST /v1/command`.
//! `bme-control` holds no program state of its own and forwards these commands directly.
//! Broadcast units (dBFS, priming delay, GOP, access unit, SRT latency) are documented
//! where each type first uses them.

use serde::{Deserialize, Serialize};

use crate::alarms::Alarm;
use crate::audio_mapping::{AudioMappingStatus, AudioMappingUpdate, MappingStorage};
use crate::config::RestartPolicy;
use crate::delay::{DelayConfig, OutputBufferConfig};
use crate::error::CoreError;

/// Canonical internal audio sample rate across all buses (Hz).
pub const CANONICAL_AUDIO_SAMPLE_RATE_HZ: u32 = 48_000;
/// AAC frame length; also the FFmpeg AAC encoder priming delay (leading filter-warmup samples
/// emitted before real audio, 21.333 ms at 48 kHz).
pub const AAC_FRAME_SAMPLES: u32 = 1024;
/// Discrete channel index ceiling on the internal bus (independent mono audio channels `1..=64`).
pub const MAX_DISCRETE_CHANNELS: u16 = 64;
/// Matrix gain ceiling: anything above is an operator typo, not a mix.
pub const MAX_GAIN_DB: f64 = 24.0;
/// Longest click-free gain ramp accepted.
pub const MAX_RAMP_MS: u32 = 5_000;

/// Explicit media health for an ingest source (never inferred from black/silence).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum IngestHealth {
    /// Video age `< 500 ms`, `format_error` and `degraded` are `None`, and every mapped audio
    /// track delivered within `1 s` (coded silence counts).
    Locked,
    /// Format or scan-type mismatch, missing audio, or an unsupported stream degraded ingest.
    Degraded { reason: String },
    /// No video frame yet, or none for at least 500 ms. `since_ms` is an elapsed age in ms,
    /// unlike `Alarm.since_ms` and `EngineLink::Unreachable.since_ms` (Unix timestamps).
    Lost { since_ms: u64 },
}

/// Contingency switching mode exposed to Bitfocus Companion and Web UI.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContingencyMode {
    /// Automatically switches between live input and freeze/slate on loss and recovery.
    #[default]
    Auto,
    /// Forces the backup slate image (or black when no slate PNG is configured) on air.
    ForceSlate,
    /// Forces live input selection regardless of automatic failover timers.
    ForceLive,
}

/// Gain/mute update for one live mix cell of a destination track.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioGainMatrix {
    /// Target destination identifier matching `DestinationConfig::id`.
    pub destination_id: String,
    /// Zero-based index into the destination's `tracks`.
    #[serde(default)]
    pub track: usize,
    /// One-based program channel (`1..=MAX_DISCRETE_CHANNELS`).
    pub input_channel: u16,
    /// 1 = left, 2 = right.
    pub output_channel: u16,
    /// Gain in decibels; must be finite and `<= MAX_GAIN_DB` (24.0 dB).
    pub gain_db: f64,
    /// When `true`, removes this channel's contribution from the mix cell.
    pub muted: bool,
    /// Linear ramp duration in ms (`0..=MAX_RAMP_MS`) to avoid audible clicks.
    pub ramp_ms: u32,
}

impl AudioGainMatrix {
    /// Validates channels, gain, and ramp. Note: `gain_db` has no lower bound.
    pub fn validate(&self) -> Result<(), CoreError> {
        if !(1..=MAX_DISCRETE_CHANNELS).contains(&self.input_channel) {
            return Err(CoreError::InvalidChannelNumber {
                channel: self.input_channel,
                max: MAX_DISCRETE_CHANNELS,
            });
        }
        if !(1..=2).contains(&self.output_channel) {
            return Err(CoreError::InvalidChannelNumber {
                channel: self.output_channel,
                max: 2,
            });
        }
        validate_gain_db("gain_db", self.gain_db)?;
        validate_ramp_ms(self.ramp_ms)
    }
}

pub(crate) fn validate_ramp_ms(ramp_ms: u32) -> Result<(), CoreError> {
    if ramp_ms <= MAX_RAMP_MS {
        return Ok(());
    }
    Err(CoreError::invalid_field(
        "ramp_ms",
        format!("{ramp_ms} exceeds {MAX_RAMP_MS}"),
    ))
}

pub(crate) fn validate_gain_db(field: &str, gain_db: f64) -> Result<(), CoreError> {
    if gain_db.is_finite() && gain_db <= MAX_GAIN_DB {
        return Ok(());
    }
    Err(CoreError::invalid_field(
        field,
        format!("{gain_db} dB must be finite and <= {MAX_GAIN_DB} dB"),
    ))
}

/// Isolated destination lifecycle states.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum DestinationState {
    /// Off air by operator command, `StayOffAir` policy, or unreadable stop file.
    Stopped,
    /// Opening the pipeline or waiting for the first byte to be accepted by the peer.
    Connecting,
    /// Connected and delivering bytes to the peer.
    Streaming,
    /// Session failed; waiting before retrying (`last_error_redacted` has secrets stripped).
    Reconnecting {
        attempt: u32,
        /// Wait duration (ms) before the next retry attempt (not a Unix timestamp).
        next_retry_ms: u64,
        last_error_redacted: String,
    },
    /// Flushing end-of-stream before releasing the destination pipeline.
    Stopping,
}

/// Operator command on one destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DestinationAction {
    Start,
    Stop,
    Reconnect,
}

/// Media-progress liveness snapshot (HTTP 200 OK alone is never liveness).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LivenessMetrics {
    /// Milliseconds since the last decoded input frame; `None` until the first frame arrives.
    pub input_last_frame_age_ms: Option<u64>,
    /// Age (ms) of the oldest video encoder's last output packet; `None` until all produce one.
    pub encoded_last_packet_age_ms: Option<u64>,
    /// `true` while the backup slate image (or black) is on air.
    pub contingency_slate_active: bool,
    /// `true` while a held input frame is on air after input loss.
    #[serde(default)]
    pub contingency_freeze_active: bool,
    /// Total ingest sessions opened since engine start (monotonic).
    pub ingest_sessions_total: u64,
    /// Input frames dropped for arriving late, too far ahead, or overflowing the raw queue.
    pub ingest_frames_dropped_total: u64,
    /// Input audio blocks that arrived late or too far ahead of the program clock.
    pub ingest_audio_late_total: u64,
    /// Raw audio blocks dropped at the AAC encoder input queue.
    #[serde(default)]
    pub audio_encoder_drops_total: u64,
    /// Output samples clamped to `[-1.0, 1.0]` or replaced from `NaN` during stereo mixing.
    pub audio_clipped_samples_total: u64,
    /// Open file descriptors from `/proc/self/fd` (0 when procfs is absent).
    pub process_open_fds: u64,
    /// Resident memory size in bytes from `/proc/self/statm` (0 when procfs is absent).
    pub process_rss_bytes: u64,
}

/// Severity grade for input A/V sync offset and packet arrival jitter.
/// Drops back to a lower level only after staying calmer for `5 s` (`CALM_MS`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncLevel {
    /// Within tolerance (offset below `max(20 ms, 1 frame)` and jitter below 50 ms).
    #[default]
    Steady,
    /// Offset at or above `max(20 ms, 1 frame)` or jitter at or above 50 ms.
    Attention,
    /// Offset at or above twice the attention threshold.
    Alert,
}

/// How well the input keeps time. It cannot see an error that was already in the signal.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct InputSyncStatus {
    pub level: SyncLevel,
    /// Added by the engine between sound and picture, without the configured delays. Positive: sound late.
    pub av_offset_ms: f64,
    /// Program Clock Reference (PCR) arrival-delay spread (max minus min) over the last second.
    pub jitter_ms: f64,
    /// Timing corrections too large to spread over time.
    pub clock_jumps_total: u64,
    /// Input frames dropped to keep pace with a faster sender clock.
    pub frames_skipped_total: u64,
    /// Input frames duplicated when a slower sender left a frame slot empty.
    pub frames_repeated_total: u64,
}

/// The output buffer and how evenly the encoder delivers. Swing is measured even while it is off.
///
/// An access unit is one compressed video or audio frame; the multiplexer combines them into one
/// output container stream.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OutputBufferStatus {
    /// Whether fixed-timestamp release pacing is currently enabled.
    pub enabled: bool,
    /// Configured buffer margin in ms (`20..=2_000`).
    pub ms: u32,
    /// EMA (`1/60`) wait time (ms) for `StreamKey::Video(0)` only, excluding configured delay;
    /// `0.0` when disabled. Multiplexer wait makes total added latency slightly smaller.
    pub holding_ms: f64,
    /// Shortest wait since the buffer or delays were set; negative: something left late.
    /// `None` until measured (buffer enabled, after 5 s warm-up).
    pub lowest_margin_ms: Option<f64>,
    /// Units that left late because the buffer was too short.
    pub late_units_total: u64,
    /// Widest per-stream arrival margin spread (ms) over the last 30–60 s (two 30 s windows),
    /// before the buffer.
    pub swing_ms: f64,
    /// Highest swing since the start or since the buffer or the delays were set.
    pub highest_swing_ms: f64,
}

/// Statistics for an SRT (Secure Reliable Transport) link, a UDP protocol that retransmits
/// lost packets within a fixed latency window. Counters reset on each new connection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct SrtLinkStatus {
    /// Round-trip time (ms). With several receivers on one listener, the worst value of each.
    pub rtt_ms: f64,
    /// Agreed with the other side: the higher of the two requests.
    pub latency_ms: u32,
    /// Packets reported lost on the wire since this connection opened.
    pub packets_lost: u64,
    /// Packets resent to recover losses since this connection opened.
    pub packets_retransmitted: u64,
    /// Too late to be of use: heard or seen as a fault.
    pub packets_dropped: u64,
}

/// Cumulative destination snapshot; counters never reset on reconnect.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DestinationStatus {
    pub id: String,
    pub state: DestinationState,
    pub bytes_sent_total: u64,
    pub failures_total: u64,
    /// Access units (single encoded video/audio frames) dropped while congested (whole GOP tails,
    /// never mid-GOP holes), awaiting a keyframe, before the first RTMP keyframe on a rebased
    /// session, or refused by the muxer adapter.
    pub dropped_units_total: u64,
    /// Absent for RTMP and while nothing is connected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub srt: Option<SrtLinkStatus>,
}

/// How the previous run of the engine ended.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum PreviousRun {
    /// The first run, or no `BME_STATE_DIR` to remember it in.
    #[default]
    Unknown,
    /// Previous run exited cleanly after shutdown.
    Clean,
    /// The engine gave up and said why.
    Failed { error: String },
    /// It ended without a word: killed, crashed, or the power went out.
    Interrupted,
}

/// What a restart does, and what the last one was about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryStatus {
    /// Configured startup behavior (`resume` or `stay_off_air`).
    pub on_restart: RestartPolicy,
    /// Persistence state for stopped destinations (reuses `MappingStorage` via `StopStore`).
    pub stops: MappingStorage,
    /// Outcome recorded for the previous engine process run.
    pub previous_run: PreviousRun,
}

impl Default for RecoveryStatus {
    /// An engine that does not report it.
    fn default() -> Self {
        Self {
            on_restart: RestartPolicy::Resume,
            stops: MappingStorage::Disabled,
            previous_run: PreviousRun::Unknown,
        }
    }
}

/// Full status served by `bme-engine` at `GET /v1/status`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EngineStatus {
    pub program_id: String,
    /// Engine uptime in milliseconds on its monotonic program clock.
    pub uptime_ms: u64,
    pub delays: DelayConfig,
    pub output_buffer: OutputBufferStatus,
    pub contingency_mode: ContingencyMode,
    pub ingest_health: IngestHealth,
    pub liveness: LivenessMetrics,
    pub input_sync: InputSyncStatus,
    pub destinations: Vec<DestinationStatus>,
    /// Instantaneous sample peak of the most recent mixed audio bus buffer per channel in dBFS
    /// (0-based index = discrete channel `1..=N`; 0 = full scale, floor -120 dBFS).
    #[serde(default)]
    pub audio_peak_dbfs: Vec<f32>,
    pub audio_mapping: AudioMappingStatus,
    #[serde(default)]
    pub recovery: RecoveryStatus,
    /// The connection of an SRT input; absent while nobody sends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_srt: Option<SrtLinkStatus>,
    #[serde(default)]
    pub alarms: Vec<Alarm>,
}

/// Command accepted by `bme-engine` at `POST /v1/command`.
///
/// `Start`, `Stop`, and `Destination` signal destination threads asynchronously (HTTP waits up to
/// 1 s for stop persistence). `SetDelays` and `SetOutputBuffer` enqueue onto the fan-out thread.
/// `SetContingency`, `SetGain`, `SetAudioMapping`, and `ResetAudioMapping` apply in-process (the
/// audio ones also queue an async state-file write).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum EngineCommand {
    /// Puts every destination on air.
    Start,
    /// Takes every destination off air; ingest and encoding keep running.
    Stop,
    SetContingency {
        mode: ContingencyMode,
    },
    SetDelays {
        delays: DelayConfig,
    },
    SetOutputBuffer {
        output_buffer: OutputBufferConfig,
    },
    SetGain {
        update: AudioGainMatrix,
    },
    /// Replaces whole mappings at once, on every track in the same instant.
    SetAudioMapping {
        update: AudioMappingUpdate,
    },
    /// Goes back to the mapping of the configuration file.
    ResetAudioMapping,
    Destination {
        id: String,
        action: DestinationAction,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gain(input: u16, output: u16, gain_db: f64, ramp_ms: u32) -> AudioGainMatrix {
        AudioGainMatrix {
            destination_id: "d".into(),
            track: 0,
            input_channel: input,
            output_channel: output,
            gain_db,
            muted: false,
            ramp_ms,
        }
    }

    #[test]
    fn validates_gain_updates() {
        assert!(gain(1, 2, -3.0, 20).validate().is_ok());
        let rejected = [
            gain(0, 1, 0.0, 0),
            gain(65, 1, 0.0, 0),
            gain(1, 3, 0.0, 0),
            gain(1, 1, f64::INFINITY, 0),
            gain(1, 1, 60.0, 0),
            gain(1, 1, 0.0, 60_000),
        ];
        for update in rejected {
            assert!(update.validate().is_err(), "{update:?}");
        }
    }

    #[test]
    fn keeps_engine_command_wire_format_stable() {
        let command = EngineCommand::Destination {
            id: "srt".into(),
            action: DestinationAction::Reconnect,
        };
        let json = serde_json::to_value(&command).expect("serialize command");
        assert_eq!(
            json,
            serde_json::json!({"command": "destination", "id": "srt", "action": "reconnect"})
        );
    }
}
