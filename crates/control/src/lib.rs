//! Control API for Bitfocus Companion (control-surface software), web clients and Prometheus.
//! Each program combines local configuration with a cached engine snapshot.
//! Commands go to the engine. Acceptance can precede delivery and persistence.

/// Live status and command router for HTTP, WebSocket, SSE, and Prometheus.
pub mod api;
/// HTTP client used to poll and command a single `bme-engine` process.
pub mod client;
/// Prometheus text exposition renderer for program and destination telemetry.
pub mod metrics;
/// In-memory snapshot mirror, engine poller tasks, and event collector.
pub mod store;

use bme_core::{Alarm, AlarmCode, ContingencyMode, EngineStatus, Severity};
use serde::{Deserialize, Serialize};

pub use api::build_router;
pub use client::{EngineClient, EngineError};
pub use metrics::render_prometheus;
pub use store::{ControlError, ControlStore};

/// Static destination facts taken from the configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DestinationSummary {
    pub id: String,
    /// SRT uses UDP with retransmission. RTMP and enhanced RTMP use TCP.
    pub protocol: String,
    /// Configured elementary video bitrate in kbit/s, excluding audio and container overhead.
    pub video_bitrate_kbps: u32,
    /// Configured MPEG Transport Stream (MPEG-TS) Constant Bitrate (CBR) muxrate in kbit/s.
    ///
    /// Includes padding but excludes network overhead. `None` when unset (for example, RTMP outputs).
    pub transport_bitrate_kbps: Option<u32>,
}

/// The last link state published by a poll or successful command.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "link", rename_all = "snake_case")]
pub enum EngineLink {
    /// Program config is loaded, but no `--engine` URL was wired for it.
    NotConfigured,
    /// Waiting for the first poll, or a poll failed.
    Unreachable {
        /// `"not polled yet"` before the first poll; otherwise the failure reason after best-effort redaction.
        error: String,
        /// Unix milliseconds at store creation or the transition from online to unreachable.
        ///
        /// Defaults to `0` when omitted during deserialization.
        #[serde(default)]
        since_ms: u64,
    },
    /// A command failure alone does not invalidate this snapshot.
    Online { status: Box<EngineStatus> },
}

/// Combined static config summary and live engine link for one program.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgramSummary {
    /// Program identifier unique across the control plane.
    pub id: String,
    pub name: String,
    /// Highest named or mapped mono channel, with a minimum of two (`2..=64`).
    pub channel_count: u16,
    pub destinations: Vec<DestinationSummary>,
    pub engine: EngineLink,
}

/// One active alarm tagged with the program it belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramAlarm {
    pub program: String,
    #[serde(flatten)]
    pub alarm: Alarm,
}

impl ProgramSummary {
    /// Active alarms for this program.
    ///
    /// While the engine does not answer, `EngineUnreachable` is the only known alarm.
    /// Returns an empty list when no engine address is configured.
    pub fn alarms(&self) -> Vec<ProgramAlarm> {
        let alarms = match &self.engine {
            EngineLink::NotConfigured => vec![],
            EngineLink::Online { status } => status.alarms.clone(),
            EngineLink::Unreachable { error, since_ms } => vec![Alarm {
                code: AlarmCode::EngineUnreachable,
                severity: Severity::Critical,
                destination: None,
                reason: error.clone(),
                since_ms: *since_ms,
            }],
        };
        let program = || self.id.clone();
        let named = alarms.into_iter().map(|alarm| ProgramAlarm {
            program: program(),
            alarm,
        });
        named.collect()
    }
}

/// Request body to select automatic failover or force the live feed or fallback slate.
///
/// A slate is a still image (or black frame) aired in place of missing live video.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContingencyCommand {
    pub mode: ContingencyMode,
}
