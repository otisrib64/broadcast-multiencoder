//! Mirror of every engine's state, published as whole snapshots.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bme_core::{redact_secrets, EngineCommand, EngineStatus, ProgramConfig};
use bme_service::{log_event, Level};
use serde_json::json;
use thiserror::Error;
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;

use crate::{DestinationSummary, EngineClient, EngineError, EngineLink, ProgramSummary};

const POLL_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ControlError {
    #[error("program '{0}' not found")]
    ProgramNotFound(String),
    #[error("destination '{destination}' not found in program '{program}'")]
    DestinationNotFound {
        program: String,
        destination: String,
    },
    #[error("program '{0}' has no engine address configured")]
    EngineNotConfigured(String),
    #[error(transparent)]
    Engine(#[from] EngineError),
}

pub type Snapshot = BTreeMap<String, ProgramSummary>;

fn summary_from_config(cfg: &ProgramConfig, engine: EngineLink) -> ProgramSummary {
    let destinations = cfg
        .destinations
        .iter()
        .map(|d| DestinationSummary {
            id: d.id.clone(),
            protocol: d.protocol.as_str().to_string(),
            video_bitrate_kbps: cfg
                .video_profiles
                .get(&d.video_profile)
                .map_or(0, |p| p.bitrate_kbps),
            transport_bitrate_kbps: d.transport_bitrate_kbps,
        })
        .collect();
    ProgramSummary {
        id: cfg.program.id.clone(),
        name: cfg.program.name.clone(),
        channel_count: cfg.declared_channel_count(),
        destinations,
        engine,
    }
}

fn link_from(result: Result<EngineStatus, EngineError>) -> EngineLink {
    match result {
        Ok(status) => EngineLink::Online { status },
        Err(err) => EngineLink::Unreachable {
            error: redact_secrets(&err.to_string()),
        },
    }
}

#[derive(Clone)]
pub struct ControlStore {
    engines: Arc<BTreeMap<String, EngineClient>>,
    /// A `watch` keeps only the latest snapshot: a slow subscriber skips ahead, never lags or dies.
    programs: watch::Sender<Snapshot>,
}

impl ControlStore {
    pub fn new(configs: &[ProgramConfig], clients: Vec<EngineClient>) -> Result<Self, String> {
        let mut engines = BTreeMap::new();
        for client in clients {
            let id = client.program_id().to_string();
            if !configs.iter().any(|cfg| cfg.program.id == id) {
                return Err(format!("--engine '{id}' matches no loaded program"));
            }
            if engines.insert(id.clone(), client).is_some() {
                return Err(format!("--engine '{id}' given twice"));
            }
        }
        let mut programs = Snapshot::new();
        for cfg in configs {
            let id = &cfg.program.id;
            let link = if engines.contains_key(id) {
                EngineLink::Unreachable {
                    error: "not polled yet".to_string(),
                }
            } else {
                EngineLink::NotConfigured
            };
            let summary = summary_from_config(cfg, link);
            if programs.insert(id.clone(), summary).is_some() {
                return Err(format!("program id '{id}' is used by two configs"));
            }
        }
        Ok(Self {
            engines: Arc::new(engines),
            programs: watch::Sender::new(programs),
        })
    }

    pub fn subscribe(&self) -> watch::Receiver<Snapshot> {
        self.programs.subscribe()
    }

    pub fn list_programs(&self) -> Vec<ProgramSummary> {
        self.programs.borrow().values().cloned().collect()
    }

    pub fn get_program(&self, id: &str) -> Result<ProgramSummary, ControlError> {
        self.programs
            .borrow()
            .get(id)
            .cloned()
            .ok_or_else(|| ControlError::ProgramNotFound(id.to_string()))
    }

    /// Forwards a command; success means the engine confirmed it.
    pub async fn execute(
        &self,
        id: &str,
        command: EngineCommand,
    ) -> Result<ProgramSummary, ControlError> {
        let program = self.get_program(id)?;
        if let Some(destination) = target_destination(&command) {
            if !program.destinations.iter().any(|d| d.id == destination) {
                return Err(ControlError::DestinationNotFound {
                    program: id.to_string(),
                    destination: destination.to_string(),
                });
            }
        }
        let engine = self
            .engines
            .get(id)
            .ok_or_else(|| ControlError::EngineNotConfigured(id.to_string()))?;
        let outcome = engine.execute(&command).await;
        log_event(
            if outcome.is_ok() {
                Level::Info
            } else {
                Level::Warn
            },
            "command_forwarded",
            json!({
                "program": id,
                "command": command,
                "error": outcome.as_ref().err().map(|e| redact_secrets(&e.to_string())),
            }),
        );
        self.publish(id, link_from(Ok(outcome?)));
        self.get_program(id)
    }

    fn publish(&self, id: &str, link: EngineLink) {
        self.programs.send_if_modified(|programs| {
            let Some(program) = programs.get_mut(id) else {
                return false;
            };
            if program.engine == link {
                return false;
            }
            log_link_change(id, &program.engine, &link);
            program.engine = link;
            true
        });
    }

    /// Refreshes one program from its engine.
    pub async fn poll(&self, id: &str) {
        if let Some(engine) = self.engines.get(id) {
            self.publish(id, link_from(engine.status().await));
        }
    }

    /// Polls every engine independently, so one hung engine never delays the others.
    pub fn spawn_pollers(&self) {
        for id in self.engines.keys() {
            let (store, id) = (self.clone(), id.clone());
            tokio::spawn(async move {
                let mut ticks = tokio::time::interval(POLL_INTERVAL);
                ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
                loop {
                    ticks.tick().await;
                    store.poll(&id).await;
                }
            });
        }
    }
}

fn target_destination(command: &EngineCommand) -> Option<&str> {
    match command {
        EngineCommand::Destination { id, .. } => Some(id),
        EngineCommand::SetGain { update } => Some(&update.destination_id),
        EngineCommand::Start
        | EngineCommand::Stop
        | EngineCommand::SetContingency { .. }
        | EngineCommand::SetDelays { .. } => None,
    }
}

fn log_link_change(id: &str, before: &EngineLink, after: &EngineLink) {
    let was_online = matches!(before, EngineLink::Online { .. });
    match after {
        EngineLink::Online { .. } if !was_online => {
            log_event(Level::Info, "engine_online", json!({ "program": id }));
        }
        EngineLink::Unreachable { error } if was_online => log_event(
            Level::Error,
            "engine_unreachable",
            json!({ "program": id, "error": error }),
        ),
        _ => {}
    }
}
