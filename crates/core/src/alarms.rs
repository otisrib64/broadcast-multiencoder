//! What is wrong right now, derived from the engine status alone, and since when.
//!
//! `bme-engine` feeds `conditions` into `AlarmBook::update` every 250 ms to log
//! alarm transitions; `bme-control` separately emits `EngineUnreachable` when an
//! engine stops answering. Pass a monotonic clock to `update` so wall-clock jumps
//! never raise or clear alarms. Note that `MappingStorage::Disabled` also triggers
//! `StateNotSaved` (warning) because stops and audio changes will not survive restart.

use serde::{Deserialize, Serialize};

use crate::audio_mapping::MappingStorage;
use crate::contracts::{ContingencyMode, DestinationState, EngineStatus, IngestHealth, SyncLevel};

/// How long a condition is steady before its alarm ends: a signal that flickers is one alarm.
const CLEAR_AFTER_MS: u64 = 3_000;

/// Machine-readable alarm identifier emitted in API responses, logs, and Prometheus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlarmCode {
    /// Raised by `bme-control`, never by the engine.
    EngineUnreachable,
    /// No decoded video frames are arriving from the input.
    InputLost,
    /// Format or scan-type mismatch (DeckLink `format_error` takes precedence over `InputLost`),
    /// missing audio track, or unsupported MPEG-TS PID (Packet Identifier).
    InputDegraded,
    /// The audience sees the slate (backup still/black) or a frozen picture instead of live input.
    NotLive,
    /// Audio/video timing drift or arrival jitter exceeded the sync thresholds.
    InputSync,
    /// One destination is connecting or reconnecting instead of streaming.
    DestinationDown,
    /// Audio mapping or stopped-destination state is saving slowly, failed, or disabled.
    StateNotSaved,
}

impl AlarmCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EngineUnreachable => "engine_unreachable",
            Self::InputLost => "input_lost",
            Self::InputDegraded => "input_degraded",
            Self::NotLive => "not_live",
            Self::InputSync => "input_sync",
            Self::DestinationDown => "destination_down",
            Self::StateNotSaved => "state_not_saved",
        }
    }

    /// How long a condition holds before it is an alarm.
    fn raise_after_ms(self) -> u64 {
        match self {
            // Opening a connection is not a failure yet.
            Self::DestinationDown => 3_000,
            Self::StateNotSaved => 1_000,
            // The engine confirmed these before it reported them.
            Self::EngineUnreachable
            | Self::InputLost
            | Self::InputDegraded
            | Self::NotLive
            | Self::InputSync => 0,
        }
    }
}

/// Alarm urgency; variants are ordered from least severe to most severe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// The audience is not affected yet.
    Warning,
    /// The audience of at least one destination is affected, or a restart would put on air what the
    /// operator stopped.
    Critical,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Warning => "warning",
            Self::Critical => "critical",
        }
    }
}

/// One active or candidate alarm condition derived from engine status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Alarm {
    pub code: AlarmCode,
    pub severity: Severity,
    /// The destination it is about; absent when it is about the whole program.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
    /// Human-readable description (already redacted for destination errors).
    pub reason: String,
    /// Unix time (ms) at which the condition began.
    pub since_ms: u64,
}

impl Alarm {
    fn is_same_condition(&self, other: &Self) -> bool {
        self.code == other.code && self.destination == other.destination
    }
}

/// State transition emitted by `AlarmBook::update` when an alarm fires, worsens, or clears.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlarmChange {
    Raised(Alarm),
    Cleared { alarm: Alarm, duration_ms: u64 },
}

struct Tracked {
    alarm: Alarm,
    /// The worst that was announced; `None` before the alarm is raised.
    announced: Option<Severity>,
    first_seen_ms: u64,
    last_seen_ms: u64,
}

/// Turns conditions into alarms with a beginning and an end.
#[derive(Default)]
pub struct AlarmBook {
    tracked: Vec<Tracked>,
}

impl AlarmBook {
    /// `now_ms` never jumps, unlike the Unix time in the alarms: a machine clock that is set must
    /// neither raise nor end an alarm.
    pub fn update(&mut self, now_ms: u64, conditions: Vec<Alarm>) -> Vec<AlarmChange> {
        for condition in conditions {
            let known = self
                .tracked
                .iter_mut()
                .find(|t| t.alarm.is_same_condition(&condition));
            match known {
                Some(tracked) => {
                    tracked.last_seen_ms = now_ms;
                    tracked.alarm.severity = condition.severity;
                    tracked.alarm.reason = condition.reason;
                }
                None => self.tracked.push(Tracked {
                    alarm: condition,
                    announced: None,
                    first_seen_ms: now_ms,
                    last_seen_ms: now_ms,
                }),
            }
        }
        let mut changes = Vec::new();
        self.tracked.retain_mut(|tracked| {
            let is_present = tracked.last_seen_ms == now_ms;
            let alarm = &tracked.alarm;
            if tracked.announced.is_none() {
                let held_ms = now_ms.saturating_sub(tracked.first_seen_ms);
                if is_present && held_ms >= alarm.code.raise_after_ms() {
                    tracked.announced = Some(alarm.severity);
                    changes.push(AlarmChange::Raised(alarm.clone()));
                }
                return is_present;
            }
            // Announced again when it gets worse, but not each time it goes back and forth.
            if tracked.announced < Some(alarm.severity) {
                tracked.announced = Some(alarm.severity);
                changes.push(AlarmChange::Raised(alarm.clone()));
            }
            if now_ms.saturating_sub(tracked.last_seen_ms) < CLEAR_AFTER_MS {
                return true;
            }
            changes.push(AlarmChange::Cleared {
                alarm: alarm.clone(),
                duration_ms: tracked.last_seen_ms.saturating_sub(tracked.first_seen_ms),
            });
            false
        });
        changes
    }

    /// Alarms that have been raised and have not yet stayed clear for `CLEAR_AFTER_MS` (3 s).
    pub fn active(&self) -> Vec<Alarm> {
        let raised = self.tracked.iter().filter(|t| t.announced.is_some());
        raised.map(|t| t.alarm.clone()).collect()
    }
}

const STOPS: &str = "stopped destinations";

/// Everything wrong in `status`. A destination that the operator stopped is not wrong.
///
/// `now_ms` must be Unix wall-clock milliseconds (stored into `Alarm.since_ms`); by contrast,
/// `AlarmBook::update` takes monotonic milliseconds.
pub fn conditions(status: &EngineStatus, now_ms: u64) -> Vec<Alarm> {
    let program = |code, severity, reason: String| Alarm {
        code,
        severity,
        destination: None,
        reason,
        since_ms: now_ms,
    };
    let mut found = Vec::new();
    match &status.ingest_health {
        IngestHealth::Locked => {}
        IngestHealth::Degraded { reason } => found.push(program(
            AlarmCode::InputDegraded,
            Severity::Warning,
            reason.clone(),
        )),
        IngestHealth::Lost { .. } => found.push(program(
            AlarmCode::InputLost,
            Severity::Critical,
            "no pictures arrive from the input".into(),
        )),
    }
    let shown = [
        (status.liveness.contingency_slate_active, "slate"),
        (status.liveness.contingency_freeze_active, "frozen picture"),
    ];
    let shown = shown.iter().find(|(is_active, _)| *is_active);
    if let Some((_, picture)) = shown {
        let mode = status.contingency_mode;
        // The operator who asked for the slate knows about it.
        let severity = if mode == ContingencyMode::ForceSlate {
            Severity::Warning
        } else {
            Severity::Critical
        };
        found.push(program(
            AlarmCode::NotLive,
            severity,
            format!("the outputs show the {picture} (contingency mode {mode:?})"),
        ));
    }
    // Measured only while the input is on air; before that, the level is an old one.
    if shown.is_none() && status.input_sync.level != SyncLevel::Steady {
        let is_alert = status.input_sync.level == SyncLevel::Alert;
        found.push(program(
            AlarmCode::InputSync,
            if is_alert {
                Severity::Critical
            } else {
                Severity::Warning
            },
            format!(
                "sound and picture {:.0} ms apart, arrivals {:.0} ms uneven",
                status.input_sync.av_offset_ms, status.input_sync.jitter_ms
            ),
        ));
    }
    let storages = [
        ("audio mapping", status.audio_mapping.storage),
        (STOPS, status.recovery.stops),
    ];
    let unsaved = storages.into_iter().filter_map(|(what, storage)| {
        let reason = match storage {
            MappingStorage::Saved => return None,
            // Normally for a few milliseconds, too short to be raised.
            MappingStorage::Saving => format!("the disk is slow to save the {what}"),
            MappingStorage::Failed | MappingStorage::Disabled => {
                format!("a restart would lose the {what}")
            }
        };
        let severity = if what == STOPS && storage == MappingStorage::Failed {
            Severity::Critical
        } else {
            Severity::Warning
        };
        Some(program(AlarmCode::StateNotSaved, severity, reason))
    });
    // One alarm for both; the last one wins a tie, and the stops matter more.
    found.extend(unsaved.max_by_key(|alarm| alarm.severity));
    found.extend(status.destinations.iter().filter_map(|destination| {
        // An SRT listener waits for receivers to pull; zero failures means none connected yet.
        let severity = if destination.failures_total == 0 {
            Severity::Warning
        } else {
            Severity::Critical
        };
        let reason = match &destination.state {
            DestinationState::Connecting => "not connected yet".to_string(),
            DestinationState::Reconnecting {
                last_error_redacted,
                ..
            } => last_error_redacted.clone(),
            DestinationState::Stopped
            | DestinationState::Streaming
            | DestinationState::Stopping => return None,
        };
        Some(Alarm {
            code: AlarmCode::DestinationDown,
            severity,
            destination: Some(destination.id.clone()),
            reason,
            since_ms: now_ms,
        })
    }));
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn down(id: &str, now_ms: u64) -> Alarm {
        Alarm {
            code: AlarmCode::DestinationDown,
            severity: Severity::Critical,
            destination: Some(id.into()),
            reason: "refused".into(),
            since_ms: now_ms,
        }
    }

    #[test]
    fn raises_only_what_lasts_and_ends_only_what_stays_well() {
        let mut book = AlarmBook::default();
        assert!(book.update(1_000, vec![down("srt", 1_000)]).is_empty());
        assert!(book.update(2_000, vec![]).is_empty());
        // A new failure starts to count again.
        assert!(book.update(3_000, vec![down("srt", 3_000)]).is_empty());
        assert!(book.update(5_900, vec![down("srt", 5_900)]).is_empty());
        let raised = book.update(6_000, vec![down("srt", 6_000)]);
        assert_eq!(raised, [AlarmChange::Raised(down("srt", 3_000))]);
        assert!(book.update(7_000, vec![]).is_empty());
        assert!(book.update(8_000, vec![down("srt", 8_000)]).is_empty());
        assert_eq!(book.active(), [down("srt", 3_000)]);
        let cleared = book.update(11_000, vec![]);
        let alarm = down("srt", 3_000);
        let duration_ms = 5_000;
        assert_eq!(cleared, [AlarmChange::Cleared { alarm, duration_ms }]);
        assert!(book.active().is_empty());
    }

    #[test]
    fn ignores_a_machine_clock_that_is_set() {
        let mut book = AlarmBook::default();
        let began = down("srt", 900_000);
        assert!(book.update(1_000, vec![began.clone()]).is_empty());
        assert!(book.update(2_000, vec![down("srt", 990_000)]).is_empty());
        let raised = book.update(4_000, vec![down("srt", 5)]);
        assert_eq!(raised, [AlarmChange::Raised(began.clone())]);
        assert!(book.update(5_000, vec![]).is_empty());
        let duration_ms = 3_000;
        let cleared = AlarmChange::Cleared {
            alarm: began,
            duration_ms,
        };
        assert_eq!(book.update(7_000, vec![]), [cleared]);
    }

    #[test]
    fn announces_an_alarm_again_only_when_it_gets_worse() {
        let mut book = AlarmBook::default();
        let not_live = |severity, now_ms| Alarm {
            code: AlarmCode::NotLive,
            severity,
            destination: None,
            reason: "slate".into(),
            since_ms: now_ms,
        };
        let severities = [
            (Severity::Warning, 1),
            (Severity::Critical, 1),
            (Severity::Warning, 0),
            (Severity::Critical, 0),
        ];
        for (now, (severity, announced)) in severities.into_iter().enumerate() {
            let changes = book.update(now as u64, vec![not_live(severity, now as u64)]);
            assert_eq!(changes.len(), announced, "at {now}");
        }
        assert_eq!(book.active(), [not_live(Severity::Critical, 0)]);
    }

    #[test]
    fn follows_each_destination_on_its_own() {
        let mut book = AlarmBook::default();
        for now in [0, 1_000, 2_000, 3_000] {
            book.update(now, vec![down("srt", now), down("rtmp", now)]);
        }
        assert_eq!(book.active().len(), 2);
        for now in [4_000, 5_000, 6_000] {
            book.update(now, vec![down("rtmp", now)]);
        }
        assert_eq!(book.active(), [down("rtmp", 0)]);
    }
}
