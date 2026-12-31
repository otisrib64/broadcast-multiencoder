//! Control programs from a web client or a panel such as Bitfocus Companion.
//! Each program has local settings and the last known engine state. An accepted
//! command may still be waiting for disk or for an output to connect.

pub mod api;
pub mod client;
pub mod metrics;
pub mod store;

use std::collections::BTreeMap;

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
    /// Video rate in kbit/s, excluding sound and packaging.
    pub video_bitrate_kbps: u32,
    /// Fixed rate of the whole transport stream in kbit/s, including padding
    /// but excluding network headers. `None` means no fixed rate was set.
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
        /// Before the first poll this says "not polled yet".
        error: String,
        /// Unix time in ms when tracking began or the engine stopped answering.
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
    /// Names from the local configuration, by channel number. Unnamed channels are absent.
    #[serde(default)]
    pub channels: BTreeMap<u16, String>,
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
    /// An unreachable engine has one alarm, even before its first poll.
    /// A program without an engine address has none.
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

/// Choose automatic switching, live video or a slate (a still picture or black).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContingencyCommand {
    pub mode: ContingencyMode,
}
