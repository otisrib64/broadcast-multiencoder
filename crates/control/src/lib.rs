//! Control-plane HTTP/WebSocket API, state store, and Prometheus metrics for
//! Bitfocus Companion and Web UI clients.
//!
//! Security invariant: DTOs expose destination IDs, protocols, bitrates, and
//! redacted lifecycle states only — never stream keys, passphrases, or raw credentials.

pub mod api;
pub mod metrics;
pub mod state;

use bme_core::{
    AudioGainMatrix, ContingencyMode, DelayConfig, DestinationState, ExecutionMode, IngestHealth,
    LivenessMetrics, ProgramTelemetryReport,
};
use serde::{Deserialize, Serialize};

pub use api::build_router;
pub use metrics::render_prometheus;
pub use state::{ControlError, ControlStore};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DestinationSummary {
    pub id: String,
    pub protocol: String,
    pub video_bitrate_kbps: u32,
    pub transport_bitrate_kbps: Option<u32>,
    pub state: DestinationState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramSummary {
    pub id: String,
    pub name: String,
    pub execution_mode: ExecutionMode,
    pub running: bool,
    pub channel_count: u16,
    pub delays: DelayConfig,
    pub ingest_health: IngestHealth,
    pub contingency_mode: ContingencyMode,
    pub liveness: LivenessMetrics,
    pub destinations: Vec<DestinationSummary>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContingencyCommand {
    pub mode: ContingencyMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DestinationAction {
    Start,
    Stop,
    Reconnect,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum ControlEvent {
    Snapshot {
        programs: Vec<ProgramSummary>,
    },
    ProgramUpdated {
        program: ProgramSummary,
    },
    DestinationChanged {
        program_id: String,
        destination: DestinationSummary,
    },
    DelaysUpdated {
        program_id: String,
        delays: DelayConfig,
    },
    AudioMatrixUpdated {
        program_id: String,
        update: AudioGainMatrix,
    },
}

pub type TelemetryIngest = ProgramTelemetryReport;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_control_events_with_redacted_destination_errors() {
        let raw_err = bme_core::redact_secrets("rtmp://ingest.local/live/secret-key-999 refused");
        let evt = ControlEvent::DestinationChanged {
            program_id: "pgm1".to_string(),
            destination: DestinationSummary {
                id: "rtmp-a".to_string(),
                protocol: "rtmp".to_string(),
                video_bitrate_kbps: 6000,
                transport_bitrate_kbps: None,
                state: DestinationState::Reconnecting {
                    attempt: 2,
                    next_retry_ms: 2000,
                    last_error_redacted: raw_err,
                },
            },
        };
        let encoded = serde_json::to_string(&evt).expect("serialize control event");
        assert!(encoded.contains("[REDACTED]"));
        assert!(!encoded.contains("secret-key-999"));
    }
}
