//! JSON shared by the engine and control service. The engine answers
//! status reads at `GET /v1/status` and takes commands at `POST /v1/command`.
//! Control caches status and forwards commands.

use serde::{Deserialize, Serialize};

use crate::alarms::Alarm;
use crate::audio_mapping::{AudioMappingStatus, AudioMappingUpdate, MappingStorage};
use crate::config::RestartPolicy;
use crate::delay::{DelayConfig, OutputBufferConfig};
use crate::error::CoreError;

pub const CANONICAL_AUDIO_SAMPLE_RATE_HZ: u32 = 48_000;
/// Samples per AAC audio frame. The encoder also needs one frame to warm up,
/// about 21 ms at 48 kHz.
pub const AAC_FRAME_SAMPLES: u32 = 1024;
/// Highest channel number in the program's shared set of mono channels.
pub const MAX_DISCRETE_CHANNELS: u16 = 64;
/// Maximum boost in decibels.
pub const MAX_GAIN_DB: f64 = 24.0;
/// Longest allowed transition between audio levels, in milliseconds.
pub const MAX_RAMP_MS: u32 = 5_000;

/// Input health follows arriving frames. A black picture or recorded silence still counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum IngestHealth {
    /// A picture arrived within 500 ms and no input problem is reported.
    /// A missing audio track has a one-second grace period when video returns.
    Locked,
    /// Wrong picture format, missing sound or an unsupported stream.
    Degraded { reason: String },
    /// No picture yet or none for 500 ms. `since_ms` is the elapsed time
    /// since the last picture or program start.
    Lost { since_ms: u64 },
}

/// What to show when pictures disappear or return.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContingencyMode {
    /// Switch automatically between live video and a frozen or standby picture.
    #[default]
    Auto,
    /// Show the slate (a backup image, or black if none is configured).
    ForceSlate,
    /// Forces live input selection regardless of automatic failover timers.
    ForceLive,
}

/// Adjust one input channel on one side of a stereo output track.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioGainMatrix {
    pub destination_id: String,
    /// Zero-based index into the destination's `tracks`.
    #[serde(default)]
    pub track: usize,
    /// One-based program channel (`1..=MAX_DISCRETE_CHANNELS`).
    pub input_channel: u16,
    /// 1 = left, 2 = right.
    pub output_channel: u16,
    /// Finite change in decibels, at most +24 dB. Zero keeps the original level.
    pub gain_db: f64,
    /// Remove the channel from this side of the mix.
    pub muted: bool,
    /// Time to reach the new level, 0 to 5,000 ms. Zero changes it immediately.
    pub ramp_ms: u32,
}

impl AudioGainMatrix {
    /// Check channel numbers, gain and transition time. Gain has no lower bound.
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

/// Connection state of a single output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum DestinationState {
    /// Off air by operator command, `StayOffAir` policy, or unreadable stop file.
    Stopped,
    /// Opening the connection or waiting for the first bytes to go out.
    Connecting,
    /// The output has started sending data.
    Streaming,
    /// Waiting to retry after a failure.
    Reconnecting {
        attempt: u32,
        /// Wait before retrying, in ms.
        next_retry_ms: u64,
        last_error_redacted: String,
    },
    /// Closing the output.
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

/// Check whether media is moving even when the HTTP service answers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LivenessMetrics {
    /// Age of the last accepted input picture in ms. `None` before the first.
    pub input_last_frame_age_ms: Option<u64>,
    /// Time in ms since the least recent video profile delivered a frame
    /// for distribution. `None` until every used profile has sent one.
    pub encoded_last_packet_age_ms: Option<u64>,
    /// `true` while the backup slate image (or black) is on air.
    pub contingency_slate_active: bool,
    /// `true` while a held input frame is on air after input loss.
    #[serde(default)]
    pub contingency_freeze_active: bool,
    /// Input attempts since engine start, including setup failures.
    pub ingest_sessions_total: u64,
    /// Counts pictures over 3 s ahead, arrivals past the reserve and raw queue
    /// drops. A late picture can still play if its time slot is free.
    pub ingest_frames_dropped_total: u64,
    /// Input audio blocks that arrived late or too far ahead of the program clock.
    pub ingest_audio_late_total: u64,
    /// Raw audio blocks dropped at the AAC encoder input queue.
    #[serde(default)]
    pub audio_encoder_drops_total: u64,
    /// Samples limited to the range −1 to 1 or replaced because they were NaN.
    pub audio_clipped_samples_total: u64,
    /// Open file descriptors from `/proc/self/fd` (0 when procfs is absent).
    pub process_open_fds: u64,
    /// Resident memory size in bytes from `/proc/self/statm` (0 when procfs is absent).
    pub process_rss_bytes: u64,
}

/// Sound and picture timing. During monitoring, severity falls only after
/// five seconds of lower readings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncLevel {
    /// Within timing limits.
    #[default]
    Steady,
    /// Offset reaches 20 ms or one frame, whichever is longer, or jitter reaches 50 ms.
    Attention,
    /// Offset at or above twice the attention threshold.
    Alert,
}

/// How well the input keeps time. It cannot see an error that was already in the signal.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct InputSyncStatus {
    pub level: SyncLevel,
    /// Timing difference added by the engine before configured delays. Positive means sound is late.
    pub av_offset_ms: f64,
    /// Spread of packet delays over the last second, measured from sender clock marks (PCR).
    pub jitter_ms: f64,
    /// Timing corrections too large to spread over time.
    pub clock_jumps_total: u64,
    /// Input frames dropped to keep pace with a faster sender clock.
    pub frames_skipped_total: u64,
    /// Input frames duplicated when a slower sender left a frame slot empty.
    pub frames_repeated_total: u64,
}

/// How long encoded frames wait before distribution. An access unit is one
/// compressed picture or audio frame. Timing variation is measured even with buffering off.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OutputBufferStatus {
    /// Whether the engine schedules each frame for a fixed time after its timestamp.
    pub enabled: bool,
    /// Configured buffer margin in ms (`20..=2_000`).
    pub ms: u32,
    /// Smoothed wait in ms for the first video profile, excluding configured delay.
    /// Resets when the distributor applies new delay or buffer settings.
    pub holding_ms: f64,
    /// Smallest timing margin in ms. Negative means late. `None` until a buffered
    /// frame is measured after the five-second warm-up.
    pub lowest_margin_ms: Option<f64>,
    /// Units that left late because the buffer was too short.
    pub late_units_total: u64,
    /// Largest spread in arrival margins for any one stream across the current
    /// and previous 30-second windows.
    pub swing_ms: f64,
    /// Highest swing since the start or since the buffer or the delays were set.
    pub highest_swing_ms: f64,
}

/// SRT gives lost packets time to be sent again. Counts restart on each connection.
/// With several receivers, each field reports its own highest value.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct SrtLinkStatus {
    /// Time in ms for a message to reach the peer and a reply to return.
    pub rtt_ms: f64,
    /// Agreed recovery window in ms.
    pub latency_ms: u32,
    /// Packets reported lost on the wire since this connection opened.
    pub packets_lost: u64,
    /// Packets resent to recover losses since this connection opened.
    pub packets_retransmitted: u64,
    /// Packets discarded because they arrived too late or could no longer arrive in time.
    pub packets_dropped: u64,
}

/// Cumulative destination snapshot; counters never reset on reconnect.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DestinationStatus {
    pub id: String,
    pub state: DestinationState,
    pub bytes_sent_total: u64,
    pub failures_total: u64,
    /// Encoded frames discarded during congestion or while waiting for a picture
    /// that can start playback. Also counts negative times after an RTMP restart
    /// and frames the stream packager refuses.
    pub dropped_units_total: u64,
    /// Absent for RTMP or when SRT statistics are unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub srt: Option<SrtLinkStatus>,
}

/// How the previous run of the engine ended.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum PreviousRun {
    /// No readable record, including a first start or disabled storage.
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

/// Startup policy, saved stops and the last recorded outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryStatus {
    pub on_restart: RestartPolicy,
    /// Whether the list of stopped destinations was saved.
    pub stops: MappingStorage,
    pub previous_run: PreviousRun,
}

impl Default for RecoveryStatus {
    /// Defaults for older engines that omit recovery details.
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
    /// Peak of each channel in the latest mixed block. Index zero is channel one.
    /// In dBFS, 0 is full scale and silence reads −120.
    #[serde(default)]
    pub audio_peak_dbfs: Vec<f32>,
    pub audio_mapping: AudioMappingStatus,
    #[serde(default)]
    pub recovery: RecoveryStatus,
    /// Absent without input SRT statistics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_srt: Option<SrtLinkStatus>,
    #[serde(default)]
    pub alarms: Vec<Alarm>,
}

/// The engine accepts these commands at `POST /v1/command`. Output workers
/// act separately. For start, stop and destination commands the HTTP handler
/// waits up to a second for pending stop saves. Mix edits queue a save when
/// storage is enabled. The distributor applies delay and buffer changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum EngineCommand {
    /// Ask every destination to start.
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
    /// Replace all tracks of the listed destinations together.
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
