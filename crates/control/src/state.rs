use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use bme_core::{
    redact_secrets, validate_delays, AudioGainMatrix, ContingencyMode, DelayConfig,
    DestinationState, ExecutionMode, IngestHealth, LivenessMetrics, ProgramConfig,
    ProgramTelemetryReport,
};
use thiserror::Error;
use tokio::sync::broadcast;

use crate::{ControlEvent, DestinationAction, DestinationSummary, ProgramSummary};

const EVENT_CHANNEL_CAPACITY: usize = 256;
const MAX_DISCRETE_CHANNELS: u16 = 64;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ControlError {
    #[error("program '{0}' not found")]
    ProgramNotFound(String),

    #[error("destination '{destination}' not found in program '{program}'")]
    DestinationNotFound {
        program: String,
        destination: String,
    },

    #[error("invalid channel {channel}: must be in 1..={max}")]
    InvalidChannel { channel: u16, max: u16 },

    #[error("invalid {stream} delay {delay_ms}ms: must be in 0..={max_ms}ms")]
    InvalidDelay {
        stream: &'static str,
        delay_ms: u32,
        max_ms: u32,
    },
}

fn sanitize_destination_state(state: DestinationState) -> DestinationState {
    match state {
        DestinationState::Reconnecting {
            attempt,
            next_retry_ms,
            last_error_redacted,
        } => DestinationState::Reconnecting {
            attempt,
            next_retry_ms,
            last_error_redacted: redact_secrets(&last_error_redacted),
        },
        other => other,
    }
}

fn summary_from_config(cfg: &ProgramConfig) -> ProgramSummary {
    let destinations = cfg
        .destinations
        .iter()
        .map(|d| {
            let video_bitrate_kbps = cfg
                .video_profiles
                .get(&d.video_profile)
                .map_or(0, |p| p.bitrate_kbps);
            DestinationSummary {
                id: d.id.clone(),
                protocol: d.protocol.as_str().to_string(),
                video_bitrate_kbps,
                transport_bitrate_kbps: d.transport_bitrate_kbps,
                state: DestinationState::Stopped,
            }
        })
        .collect();

    ProgramSummary {
        id: cfg.program.id.clone(),
        name: cfg.program.name.clone(),
        execution_mode: ExecutionMode::Simulated,
        running: false,
        channel_count: cfg.declared_channel_count(),
        delays: cfg.delays,
        ingest_health: IngestHealth::Lost { since_ms: 0 },
        contingency_mode: ContingencyMode::Auto,
        liveness: LivenessMetrics::default(),
        destinations,
    }
}

/// Thread-safe control plane store with bounded event broadcast for Companion & Web UI.
#[derive(Clone)]
pub struct ControlStore {
    programs: Arc<RwLock<BTreeMap<String, ProgramSummary>>>,
    events: broadcast::Sender<ControlEvent>,
}

impl ControlStore {
    pub fn from_configs(configs: &[ProgramConfig]) -> Self {
        let mut map = BTreeMap::new();
        for cfg in configs {
            map.insert(cfg.program.id.clone(), summary_from_config(cfg));
        }
        let (events, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Self {
            programs: Arc::new(RwLock::new(map)),
            events,
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ControlEvent> {
        self.events.subscribe()
    }

    pub fn list_programs(&self) -> Vec<ProgramSummary> {
        let guard = self.programs.read().expect("control store lock poisoned");
        guard.values().cloned().collect()
    }

    pub fn get_program(&self, id: &str) -> Result<ProgramSummary, ControlError> {
        let guard = self.programs.read().expect("control store lock poisoned");
        guard
            .get(id)
            .cloned()
            .ok_or_else(|| ControlError::ProgramNotFound(id.to_string()))
    }

    pub fn start_program(&self, id: &str) -> Result<ProgramSummary, ControlError> {
        let updated = {
            let mut guard = self.programs.write().expect("control store lock poisoned");
            let prog = guard
                .get_mut(id)
                .ok_or_else(|| ControlError::ProgramNotFound(id.to_string()))?;
            prog.running = true;
            if prog.execution_mode == ExecutionMode::Simulated {
                prog.ingest_health = IngestHealth::Locked;
            }
            for dest in &mut prog.destinations {
                dest.state = DestinationState::Connecting;
            }
            prog.clone()
        };
        let _ = self.events.send(ControlEvent::ProgramUpdated {
            program: updated.clone(),
        });
        Ok(updated)
    }

    pub fn stop_program(&self, id: &str) -> Result<ProgramSummary, ControlError> {
        let updated = {
            let mut guard = self.programs.write().expect("control store lock poisoned");
            let prog = guard
                .get_mut(id)
                .ok_or_else(|| ControlError::ProgramNotFound(id.to_string()))?;
            prog.running = false;
            prog.ingest_health = IngestHealth::Lost { since_ms: 0 };
            prog.liveness = LivenessMetrics::default();
            for dest in &mut prog.destinations {
                dest.state = DestinationState::Stopped;
            }
            prog.clone()
        };
        let _ = self.events.send(ControlEvent::ProgramUpdated {
            program: updated.clone(),
        });
        Ok(updated)
    }

    pub fn set_contingency(
        &self,
        id: &str,
        mode: ContingencyMode,
    ) -> Result<ProgramSummary, ControlError> {
        let updated = {
            let mut guard = self.programs.write().expect("control store lock poisoned");
            let prog = guard
                .get_mut(id)
                .ok_or_else(|| ControlError::ProgramNotFound(id.to_string()))?;
            prog.contingency_mode = mode;
            prog.liveness.contingency_slate_active = match mode {
                ContingencyMode::ForceSlate => true,
                ContingencyMode::ForceLive => false,
                ContingencyMode::Auto => matches!(prog.ingest_health, IngestHealth::Lost { .. }),
            };
            prog.clone()
        };
        let _ = self.events.send(ControlEvent::ProgramUpdated {
            program: updated.clone(),
        });
        Ok(updated)
    }

    pub fn set_delays(
        &self,
        id: &str,
        delays: DelayConfig,
    ) -> Result<ProgramSummary, ControlError> {
        validate_delays(delays).map_err(|err| match err {
            bme_core::CoreError::InvalidDelayMs {
                stream,
                delay_ms,
                max_ms,
            } => ControlError::InvalidDelay {
                stream,
                delay_ms,
                max_ms,
            },
            _ => ControlError::InvalidDelay {
                stream: "unknown",
                delay_ms: 0,
                max_ms: bme_core::MAX_DELAY_MS,
            },
        })?;

        let updated = {
            let mut guard = self.programs.write().expect("control store lock poisoned");
            let prog = guard
                .get_mut(id)
                .ok_or_else(|| ControlError::ProgramNotFound(id.to_string()))?;
            prog.delays = delays;
            prog.clone()
        };
        let _ = self.events.send(ControlEvent::DelaysUpdated {
            program_id: id.to_string(),
            delays,
        });
        Ok(updated)
    }

    pub fn apply_telemetry(
        &self,
        id: &str,
        report: ProgramTelemetryReport,
    ) -> Result<ProgramSummary, ControlError> {
        let updated = {
            let mut guard = self.programs.write().expect("control store lock poisoned");
            let prog = guard
                .get_mut(id)
                .ok_or_else(|| ControlError::ProgramNotFound(id.to_string()))?;
            prog.execution_mode = ExecutionMode::LiveEngine;
            prog.running = report.running;
            prog.ingest_health = report.ingest_health;
            prog.liveness = report.liveness;
            for dest_update in report.destination_states {
                if let Some(dest) = prog
                    .destinations
                    .iter_mut()
                    .find(|d| d.id == dest_update.id)
                {
                    dest.state = sanitize_destination_state(dest_update.state);
                }
            }
            prog.clone()
        };
        let _ = self.events.send(ControlEvent::ProgramUpdated {
            program: updated.clone(),
        });
        Ok(updated)
    }

    pub fn apply_destination_action(
        &self,
        program_id: &str,
        dest_id: &str,
        action: DestinationAction,
    ) -> Result<DestinationSummary, ControlError> {
        let updated_dest = {
            let mut guard = self.programs.write().expect("control store lock poisoned");
            let prog = guard
                .get_mut(program_id)
                .ok_or_else(|| ControlError::ProgramNotFound(program_id.to_string()))?;
            let dest = prog
                .destinations
                .iter_mut()
                .find(|d| d.id == dest_id)
                .ok_or_else(|| ControlError::DestinationNotFound {
                    program: program_id.to_string(),
                    destination: dest_id.to_string(),
                })?;
            dest.state = match action {
                DestinationAction::Start | DestinationAction::Reconnect => {
                    DestinationState::Connecting
                }
                DestinationAction::Stop => DestinationState::Stopped,
            };
            dest.clone()
        };
        let _ = self.events.send(ControlEvent::DestinationChanged {
            program_id: program_id.to_string(),
            destination: updated_dest.clone(),
        });
        Ok(updated_dest)
    }

    pub fn apply_audio_matrix(
        &self,
        program_id: &str,
        update: AudioGainMatrix,
    ) -> Result<AudioGainMatrix, ControlError> {
        validate_channel(update.input_channel)?;
        validate_channel(update.output_channel)?;

        let guard = self.programs.read().expect("control store lock poisoned");
        let prog = guard
            .get(program_id)
            .ok_or_else(|| ControlError::ProgramNotFound(program_id.to_string()))?;
        if !prog
            .destinations
            .iter()
            .any(|d| d.id == update.destination_id)
        {
            return Err(ControlError::DestinationNotFound {
                program: program_id.to_string(),
                destination: update.destination_id.clone(),
            });
        }
        drop(guard);

        let _ = self.events.send(ControlEvent::AudioMatrixUpdated {
            program_id: program_id.to_string(),
            update: update.clone(),
        });
        Ok(update)
    }
}

fn validate_channel(channel: u16) -> Result<(), ControlError> {
    if (1..=MAX_DISCRETE_CHANNELS).contains(&channel) {
        return Ok(());
    }
    Err(ControlError::InvalidChannel {
        channel,
        max: MAX_DISCRETE_CHANNELS,
    })
}
