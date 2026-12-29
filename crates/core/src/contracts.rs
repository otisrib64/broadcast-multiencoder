//! Wire contract between `bme-engine` (source of truth) and `bme-control`.

use serde::{Deserialize, Serialize};

use crate::alarms::Alarm;
use crate::audio_mapping::{AudioMappingStatus, AudioMappingUpdate, MappingStorage};
use crate::config::RestartPolicy;
use crate::delay::{DelayConfig, OutputBufferConfig};
use crate::error::CoreError;

/// Canonical internal audio sample rate across all buses (Hz).
pub const CANONICAL_AUDIO_SAMPLE_RATE_HZ: u32 = 48_000;
/// AAC frame length; also the FFmpeg AAC encoder priming delay (21.333 ms at 48 kHz).
pub const AAC_FRAME_SAMPLES: u32 = 1024;
/// Highest discrete channel index supported by the audio bus.
pub const MAX_DISCRETE_CHANNELS: u16 = 64;
/// Matrix gain ceiling: anything above is an operator typo, not a mix.
pub const MAX_GAIN_DB: f64 = 24.0;
/// Longest click-free gain ramp accepted.
pub const MAX_RAMP_MS: u32 = 5_000;

/// Explicit media health for an ingest source (never inferred from black/silence).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum IngestHealth {
    Locked,
    Degraded { reason: String },
    Lost { since_ms: u64 },
}

/// Contingency switching mode exposed to Bitfocus Companion and Web UI.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContingencyMode {
    #[default]
    Auto,
    ForceSlate,
    ForceLive,
}

/// Gain/mute update for one live mix cell of a destination track.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioGainMatrix {
    pub destination_id: String,
    /// Zero-based index into the destination's `tracks`.
    #[serde(default)]
    pub track: usize,
    /// One-based program channel.
    pub input_channel: u16,
    /// 1 = left, 2 = right.
    pub output_channel: u16,
    pub gain_db: f64,
    pub muted: bool,
    pub ramp_ms: u32,
}

impl AudioGainMatrix {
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
    Stopped,
    Connecting,
    Streaming,
    Reconnecting {
        attempt: u32,
        next_retry_ms: u64,
        last_error_redacted: String,
    },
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
    /// `None` until the first frame ever arrives.
    pub input_last_frame_age_ms: Option<u64>,
    pub encoded_last_packet_age_ms: Option<u64>,
    pub contingency_slate_active: bool,
    #[serde(default)]
    pub contingency_freeze_active: bool,
    pub ingest_sessions_total: u64,
    pub ingest_frames_dropped_total: u64,
    /// Blocks of sound that arrived too late and were heard as silence.
    pub ingest_audio_late_total: u64,
    #[serde(default)]
    pub audio_encoder_drops_total: u64,
    pub audio_clipped_samples_total: u64,
    pub process_open_fds: u64,
    pub process_rss_bytes: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncLevel {
    #[default]
    Steady,
    Attention,
    Alert,
}

/// How well the input keeps time. It cannot see an error that was already in the signal.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct InputSyncStatus {
    pub level: SyncLevel,
    /// Added by the engine between sound and picture, without the configured delays. Positive: sound late.
    pub av_offset_ms: f64,
    /// Difference between the earliest and the latest arrival of the last second.
    pub jitter_ms: f64,
    /// Timing corrections too large to spread over time.
    pub clock_jumps_total: u64,
    pub frames_skipped_total: u64,
    pub frames_repeated_total: u64,
}

/// The output buffer, and how evenly the encoder delivers. The swing is measured even while it is off.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OutputBufferStatus {
    pub enabled: bool,
    pub ms: u32,
    /// How long pictures wait in the buffer right now, without the configured delay. The latency
    /// grows by a little less: without the buffer they wait for their sound in the multiplexer.
    pub holding_ms: f64,
    /// Shortest wait since the buffer was set; negative: something left late.
    pub lowest_margin_ms: Option<f64>,
    /// Units that left late because the buffer was too short.
    pub late_units_total: u64,
    /// How uneven the encoder delivered in the last minute: slowest minus fastest unit of the
    /// worst stream, before the buffer.
    pub swing_ms: f64,
    /// Highest swing since the start or since the buffer or the delays were set.
    pub highest_swing_ms: f64,
}

/// The SRT connection as our side measures it. Its counters start again with each connection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct SrtLinkStatus {
    /// With several receivers on one listener, the worst value of each.
    pub rtt_ms: f64,
    /// Agreed with the other side: the higher of the two requests.
    pub latency_ms: u32,
    pub packets_lost: u64,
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
    /// Access units discarded while congested (always whole GOP tails, never mid-GOP holes).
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
    Clean,
    /// The engine gave up and said why.
    Failed {
        error: String,
    },
    /// It ended without a word: killed, crashed, or the power went out.
    Interrupted,
}

/// What a restart does, and what the last one was about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryStatus {
    pub on_restart: RestartPolicy,
    /// Whether the destinations that the operator stopped are remembered.
    pub stops: MappingStorage,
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
    pub uptime_ms: u64,
    pub delays: DelayConfig,
    pub output_buffer: OutputBufferStatus,
    pub contingency_mode: ContingencyMode,
    pub ingest_health: IngestHealth,
    pub liveness: LivenessMetrics,
    pub input_sync: InputSyncStatus,
    pub destinations: Vec<DestinationStatus>,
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
