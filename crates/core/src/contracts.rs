use serde::{Deserialize, Serialize};

use crate::config::ColorSpace;
use crate::delay::{DelayConfig, DelayPlan};
use crate::error::CoreError;

/// Default AAC priming delay (1024 samples @ 48 kHz = 21.333 ms).
pub const DEFAULT_AAC_PRIMING_SAMPLES: u32 = 1024;
/// Canonical internal audio sample rate across all buses (Hz).
pub const CANONICAL_AUDIO_SAMPLE_RATE_HZ: u32 = 48_000;

/// Distinguishes simulated control-store state from live engine telemetry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    #[default]
    Simulated,
    LiveEngine,
}

/// Explicit media health for an ingest source (never inferred from black/silence).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum IngestHealth {
    Locked,
    Degraded { reason: String },
    Lost { since_ms: u64 },
}

/// Canonical video caps contract crossing ingest, contingency, and video graph boundaries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoCaps {
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub interlaced: bool,
    pub color: ColorSpace,
    pub bit_depth: u8,
}

/// Contingency switching mode exposed to Bitfocus Companion and Web UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContingencyMode {
    Auto,
    ForceSlate,
    ForceLive,
}

/// Canonical discrete audio bus specification (`channel-mask=0`, 48 kHz F32LE).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioBusSpec {
    pub sample_rate_hz: u32,
    pub channel_count: u16,
    pub unpositioned_mask: bool,
    pub aac_priming_samples: u32,
}

impl AudioBusSpec {
    /// Creates a canonical 48 kHz unpositioned discrete bus for `channel_count` channels.
    pub fn discrete(channel_count: u16) -> Self {
        Self {
            sample_rate_hz: CANONICAL_AUDIO_SAMPLE_RATE_HZ,
            channel_count,
            unpositioned_mask: true,
            aac_priming_samples: DEFAULT_AAC_PRIMING_SAMPLES,
        }
    }
}

/// Sparse gain/mute update for a live audio matrix cell (Step 4 click-free ramp).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioGainMatrix {
    pub destination_id: String,
    pub input_channel: u16,
    pub output_channel: u16,
    pub gain_db: f64,
    pub muted: bool,
    pub ramp_ms: u32,
}

/// Discriminated union for isolated destination lifecycle states (zero boolean flags).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum DestinationState {
    Stopped,
    Connecting,
    Streaming {
        bytes_sent: u64,
    },
    Reconnecting {
        attempt: u32,
        next_retry_ms: u64,
        last_error_redacted: String,
    },
    Stopping,
}

/// Real media-progress liveness snapshot (HTTP 200 OK alone is never liveness).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LivenessMetrics {
    pub input_last_frame_age_ms: u64,
    pub encoded_last_packet_age_ms: u64,
    pub contingency_slate_active: bool,
    pub nvenc_active_sessions: u32,
    pub process_open_fds: u64,
}

/// Telemetry heartbeat pushed by a live `bme-engine` container into `bme-control`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramTelemetryReport {
    pub running: bool,
    pub ingest_health: IngestHealth,
    pub liveness: LivenessMetrics,
    #[serde(default)]
    pub destination_states: Vec<DestinationTelemetry>,
}

/// Per-destination state snapshot inside a live telemetry heartbeat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DestinationTelemetry {
    pub id: String,
    pub state: DestinationState,
}

/// Contract 1 (Socket 1): pluggable ingest source (SRT -> DeckLink -> NDI / ST 2110).
pub trait IngestAdapter {
    fn id(&self) -> &str;
    fn video_caps(&self) -> &VideoCaps;
    fn audio_spec(&self) -> AudioBusSpec;
    fn health(&self) -> IngestHealth;
}

/// Contract 2 (Socket 2): GPU-first video graph with pre-encode tee for SDR / dual HDR+SDR.
pub trait VideoGraph {
    fn profile_ids(&self) -> Vec<&str>;
    fn request_keyframe(&self, profile_id: &str) -> Result<(), CoreError>;
}

/// Contract 3 (Socket 3): unpositioned discrete audio bus (`channel-mask=0`, 48 kHz F32LE).
pub trait AudioBus {
    fn spec(&self) -> AudioBusSpec;
    fn apply_matrix_update(&mut self, update: AudioGainMatrix) -> Result<(), CoreError>;
}

/// Contract 4 (Socket 4): isolated per-destination pipeline (`appsink -> appsrc`, leaky, backoff).
pub trait DestinationSink {
    fn id(&self) -> &str;
    fn state(&self) -> DestinationState;
    fn start(&mut self) -> Result<(), CoreError>;
    fn stop(&mut self) -> Result<(), CoreError>;
    fn reconnect(&mut self) -> Result<(), CoreError>;
}

/// Independent video/audio delay control contract (implemented by GStreamer queue/offset nodes).
pub trait DelayController {
    fn current_plan(&self) -> DelayPlan;
    fn set_delays(&mut self, delays: DelayConfig) -> Result<DelayPlan, CoreError>;
}
