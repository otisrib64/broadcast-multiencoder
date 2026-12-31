//! Cache one snapshot per program and notify subscribers of changes.
//! Each engine has its own poller and event cursor. Copied events join
//! the control process's history under new local IDs.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bme_core::{
    redact_secrets, AlarmCode, AudioMappingStatus, EngineCommand, EngineStatus, ProgramConfig,
};
use bme_service::events::{history, unix_ms, Event};
use bme_service::{log_event, Level};
use serde_json::{json, Value};
use thiserror::Error;
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;

use crate::{
    DestinationSummary, EngineClient, EngineError, EngineLink, ProgramAlarm, ProgramSummary,
};

/// Suppress a recovery event if the first poll succeeds.
const NOT_POLLED_YET: &str = "not polled yet";
const POLL_INTERVAL: Duration = Duration::from_millis(500);
/// At 100 events per full page, 20 pages cover the engine's 2,000-event history.
const MAX_PAGES_PER_POLL: usize = 20;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ControlError {
    /// Unknown program (HTTP 404).
    #[error("program '{0}' not found")]
    ProgramNotFound(String),
    /// Destination missing from the local configuration (HTTP 404).
    #[error("destination '{destination}' not found in program '{program}'")]
    DestinationNotFound {
        program: String,
        destination: String,
    },
    /// No engine address for this program (HTTP 503).
    #[error("program '{0}' has no engine address configured")]
    EngineNotConfigured(String),
    /// Engine refusal (HTTP 409 or 422) or no usable reply (HTTP 502).
    #[error(transparent)]
    Engine(#[from] EngineError),
}

/// Keep programs in ID order in every snapshot.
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
        channels: cfg.channels.clone(),
        destinations,
        engine,
    }
}

fn link_from(result: Result<EngineStatus, EngineError>) -> EngineLink {
    match result {
        Ok(status) => EngineLink::Online {
            status: Box::new(status),
        },
        Err(err) => EngineLink::Unreachable {
            error: redact_secrets(&err.to_string()),
            since_ms: unix_ms(),
        },
    }
}

struct Engine {
    client: EngineClient,
    /// Changes at both ends of a command attempt so polls can detect overlap.
    commands: AtomicU64,
}

/// Last engine event copied into local history.
#[derive(Default)]
struct EventCursor {
    run_id: u64,
    after: u64,
    is_failing: bool,
}

#[derive(Clone)]
pub struct ControlStore {
    engines: Arc<BTreeMap<String, Engine>>,
    /// Slow subscribers skip intermediate snapshots.
    programs: watch::Sender<Snapshot>,
}

impl ControlStore {
    /// Reject duplicate IDs and engines without matching programs.
    /// Programs without an engine start as `NotConfigured`.
    pub fn new(configs: &[ProgramConfig], clients: Vec<EngineClient>) -> Result<Self, String> {
        let mut engines = BTreeMap::new();
        for client in clients {
            let id = client.program_id().to_string();
            if !configs.iter().any(|cfg| cfg.program.id == id) {
                return Err(format!("--engine '{id}' matches no loaded program"));
            }
            let engine = Engine {
                client,
                commands: AtomicU64::new(0),
            };
            if engines.insert(id.clone(), engine).is_some() {
                return Err(format!("--engine '{id}' given twice"));
            }
        }
        let mut programs = Snapshot::new();
        for cfg in configs {
            let id = &cfg.program.id;
            let link = if engines.contains_key(id) {
                EngineLink::Unreachable {
                    error: NOT_POLLED_YET.to_string(),
                    since_ms: unix_ms(),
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

    /// Check local destination IDs before forwarding. Only successful replies
    /// update the cache and they can arrive out of order. Keep secrets out of
    /// commands because the event history includes the full command.
    /// `operator` only goes into that history: nobody checks the name.
    pub async fn execute(
        &self,
        id: &str,
        command: EngineCommand,
        operator: Option<&str>,
    ) -> Result<ProgramSummary, ControlError> {
        let program = self.get_program(id)?;
        let is_known = |wanted: &&str| program.destinations.iter().any(|d| d.id == **wanted);
        let targets = target_destinations(&command);
        if let Some(destination) = targets.iter().find(|target| !is_known(target)) {
            return Err(ControlError::DestinationNotFound {
                program: id.to_string(),
                destination: destination.to_string(),
            });
        }
        let engine = self.engine(id)?;
        engine.commands.fetch_add(1, Ordering::SeqCst);
        let outcome = engine.client.execute(&command).await;
        engine.commands.fetch_add(1, Ordering::SeqCst);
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
                "operator": operator,
                "error": outcome.as_ref().err().map(|e| redact_secrets(&e.to_string())),
            }),
        );
        self.publish(id, link_from(Ok(outcome?)));
        self.get_program(id)
    }

    /// Read the current mix from the engine to reduce the risk of overwriting a newer edit.
    pub async fn audio_mapping(&self, id: &str) -> Result<AudioMappingStatus, ControlError> {
        self.get_program(id)?;
        Ok(self.engine(id)?.client.status().await?.audio_mapping)
    }

    pub async fn config(&self, id: &str) -> Result<ProgramConfig, ControlError> {
        self.get_program(id)?;
        Ok(self.engine(id)?.client.config().await?)
    }

    pub async fn info(&self, id: &str) -> Result<Value, ControlError> {
        self.get_program(id)?;
        Ok(self.engine(id)?.client.info().await?)
    }

    /// Includes alarms raised here when an engine stops answering.
    pub fn alarms(&self) -> Vec<ProgramAlarm> {
        let programs = self.programs.borrow();
        programs.values().flat_map(ProgramSummary::alarms).collect()
    }

    fn engine(&self, id: &str) -> Result<&Engine, ControlError> {
        self.engines
            .get(id)
            .ok_or_else(|| ControlError::EngineNotConfigured(id.to_string()))
    }

    fn publish(&self, id: &str, mut link: EngineLink) {
        self.programs.send_if_modified(|programs| {
            let Some(program) = programs.get_mut(id) else {
                return false;
            };
            // Keep the start of the outage across retries, even if the error changes.
            if let (
                EngineLink::Unreachable {
                    since_ms: first, ..
                },
                EngineLink::Unreachable { since_ms, .. },
            ) = (&program.engine, &mut link)
            {
                *since_ms = *first;
            }
            if program.engine == link {
                return false;
            }
            log_link_change(id, &program.engine, &link);
            log_engine_alarm(program, link.clone());
            program.engine = link;
            true
        });
    }

    /// Discard the reply if a command started or finished between the two counter reads.
    pub async fn poll(&self, id: &str) {
        let Some(engine) = self.engines.get(id) else {
            return;
        };
        let commands = engine.commands.load(Ordering::SeqCst);
        let link = link_from(engine.client.status().await);
        if engine.commands.load(Ordering::SeqCst) == commands {
            self.publish(id, link);
        }
    }

    /// Copy events here so readers can still see them after an engine restart.
    async fn collect_events(&self, id: &str, cursor: &mut EventCursor) {
        for _ in 0..MAX_PAGES_PER_POLL {
            if !self.collect_page(id, cursor).await {
                return;
            }
        }
    }

    async fn collect_page(&self, id: &str, cursor: &mut EventCursor) -> bool {
        let Some(engine) = self.engines.get(id) else {
            return false;
        };
        let page = match engine.client.events(cursor.run_id, cursor.after).await {
            Ok(page) => page,
            Err(err) => {
                if !cursor.is_failing {
                    let error = redact_secrets(&err.to_string());
                    log_event(
                        Level::Warn,
                        "events_unavailable",
                        json!({ "program": id, "error": error }),
                    );
                }
                cursor.is_failing = true;
                return false;
            }
        };
        if page.missed > 0 {
            log_event(
                Level::Warn,
                "events_missed",
                json!({ "program": id, "events": page.missed }),
            );
        }
        // A short page can still have a successor because pages have a byte limit.
        let may_have_more = !page.events.is_empty();
        for event in page.events {
            // Keep the engine's timestamp even when collecting a backlog.
            history().record(Event {
                program: Some(id.to_string()),
                ..(*event).clone()
            });
        }
        *cursor = EventCursor {
            run_id: page.run_id,
            after: page.next_after,
            is_failing: false,
        };
        may_have_more
    }

    fn is_online(&self, id: &str) -> bool {
        let programs = self.programs.borrow();
        let engine = programs.get(id).map(|program| &program.engine);
        matches!(engine, Some(EngineLink::Online { .. }))
    }

    /// Start one background task per engine on the current runtime.
    pub fn spawn_pollers(&self) {
        for id in self.engines.keys() {
            let (store, id) = (self.clone(), id.clone());
            tokio::spawn(async move {
                let mut ticks = tokio::time::interval(POLL_INTERVAL);
                // Avoid a burst of catch-up polls after a slow or timed-out engine request.
                ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
                let mut cursor = EventCursor::default();
                loop {
                    ticks.tick().await;
                    store.poll(&id).await;
                    if store.is_online(&id) {
                        store.collect_events(&id, &mut cursor).await;
                    }
                }
            });
        }
    }
}

fn target_destinations(command: &EngineCommand) -> Vec<&str> {
    match command {
        EngineCommand::Destination { id, .. } => vec![id],
        EngineCommand::SetGain { update } => vec![&update.destination_id],
        EngineCommand::SetAudioMapping { update } => {
            update.destinations.iter().map(|d| d.id.as_str()).collect()
        }
        EngineCommand::Start
        | EngineCommand::Stop
        | EngineCommand::SetContingency { .. }
        | EngineCommand::SetDelays { .. }
        | EngineCommand::SetOutputBuffer { .. }
        | EngineCommand::ResetAudioMapping => vec![],
    }
}

/// Control reports outages for the engine. Ignore the initial placeholder
/// when deciding whether to announce recovery.
fn log_engine_alarm(program: &ProgramSummary, link: EngineLink) {
    let before = match &program.engine {
        EngineLink::Unreachable { error, .. } if error == NOT_POLLED_YET => None,
        _ => program.alarms().pop().filter(is_engine_alarm),
    };
    let next = ProgramSummary {
        engine: link,
        ..program.clone()
    };
    match (before, next.alarms().pop().filter(is_engine_alarm)) {
        (None, Some(raised)) => log_event(Level::Error, "alarm_raised", json!(raised)),
        (Some(cleared), None) => {
            let mut details = json!(cleared);
            details["duration_ms"] = json!(unix_ms().saturating_sub(cleared.alarm.since_ms));
            log_event(Level::Info, "alarm_cleared", details);
        }
        _ => {}
    }
}

fn is_engine_alarm(alarm: &ProgramAlarm) -> bool {
    alarm.alarm.code == AlarmCode::EngineUnreachable
}

fn log_link_change(id: &str, before: &EngineLink, after: &EngineLink) {
    let was_online = matches!(before, EngineLink::Online { .. });
    match after {
        EngineLink::Online { .. } if !was_online => {
            log_event(Level::Info, "engine_online", json!({ "program": id }));
        }
        EngineLink::Unreachable { error, .. } if was_online => log_event(
            Level::Error,
            "engine_unreachable",
            json!({ "program": id, "error": error }),
        ),
        _ => {}
    }
}
