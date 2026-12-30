//! Control plane for Bitfocus Companion, Web UI, and Prometheus.
//!
//! Holds no program state of its own: it mirrors what each `bme-engine` reports and
//! forwards commands to it. A command is acknowledged only after the engine applied it.
//!
//! Security invariant: DTOs expose destination IDs, protocols, bitrates, and
//! redacted lifecycle states only — never stream keys, passphrases, or raw credentials.

pub mod api;
pub mod client;
pub mod metrics;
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
    pub protocol: String,
    pub video_bitrate_kbps: u32,
    pub transport_bitrate_kbps: Option<u32>,
}

/// What the control plane currently knows about a program's engine.
///
/// Live status exists only while the engine answers, so stale data can never be shown as live.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "link", rename_all = "snake_case")]
pub enum EngineLink {
    NotConfigured,
    Unreachable {
        error: String,
        /// Unix time of the first attempt that failed.
        #[serde(default)]
        since_ms: u64,
    },
    Online {
        status: Box<EngineStatus>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgramSummary {
    pub id: String,
    pub name: String,
    pub channel_count: u16,
    pub destinations: Vec<DestinationSummary>,
    pub engine: EngineLink,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramAlarm {
    pub program: String,
    #[serde(flatten)]
    pub alarm: Alarm,
}

impl ProgramSummary {
    /// While the engine does not answer, that is the only thing known about the program.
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContingencyCommand {
    pub mode: ContingencyMode,
}
