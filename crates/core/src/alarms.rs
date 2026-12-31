//! The engine checks its status for problems about every 250 ms.
//! A problem must last long enough to raise an alarm. Brief recoveries
//! keep the same alarm open. Control reports unreachable engines separately.

use serde::{Deserialize, Serialize};

use crate::audio_mapping::MappingStorage;
use crate::contracts::{ContingencyMode, DestinationState, EngineStatus, IngestHealth, SyncLevel};

/// Wait for steady recovery so a flickering signal raises just one alarm.
const CLEAR_AFTER_MS: u64 = 3_000;

/// Alarm code shared by the API, logs and metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlarmCode {
    /// Raised by `bme-control`, never by the engine.
    EngineUnreachable,
    /// No recent input picture.
    InputLost,
    /// Wrong video format, a missing audio track or an unsupported stream.
    /// A capture card format error takes priority over picture loss.
    InputDegraded,
    /// The program shows a frozen picture or a slate (a backup image or black).
    NotLive,
    /// Sound and picture are out of step, or packets arrive unevenly.
    InputSync,
    /// One destination is connecting or reconnecting instead of streaming.
    DestinationDown,
    /// Audio mapping state is saving slowly, failed, or disabled.
    StateNotSaved,
    /// Stopped-destination state is saving slowly, failed, or disabled.
    StopsNotSaved,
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
            Self::StopsNotSaved => "stops_not_saved",
        }
    }

    /// How long a condition holds before it is an alarm.
    fn raise_after_ms(self) -> u64 {
        match self {
            // Opening a connection is not a failure yet.
            Self::DestinationDown => 3_000,
            Self::StateNotSaved | Self::StopsNotSaved => 1_000,
            Self::EngineUnreachable
            | Self::InputLost
            | Self::InputDegraded
            | Self::NotLive
            | Self::InputSync => 0,
        }
    }
}

/// Ordered from least to most urgent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Check the program. This can include a deliberate switch to the slate.
    Warning,
    /// Urgent, for example lost video or a stopped output that could restart.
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

/// One problem affecting a program or a single destination.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Alarm {
    pub code: AlarmCode,
    pub severity: Severity,
    /// `None` for the whole program.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
    /// Explanation for the operator. Destination errors have already been filtered for secrets.
    pub reason: String,
    /// Unix time (ms) at which the condition began.
    pub since_ms: u64,
}

impl Alarm {
    fn is_same_condition(&self, other: &Self) -> bool {
        self.code == other.code && self.destination == other.destination
    }
}

/// A new alarm, a new peak severity or a recovery.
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
    /// Use monotonic milliseconds here so setting the system clock cannot change alarm timers.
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
            // Report a new peak once, even if severity later falls and rises again.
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

/// Find problems in the latest status. Use Unix milliseconds for the reported
/// start time. A destination stopped by the operator is expected to be idle.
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
    // Ignore the last live timing reading during a freeze or slate.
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
        (
            AlarmCode::StateNotSaved,
            "audio mapping",
            status.audio_mapping.storage,
        ),
        (
            AlarmCode::StopsNotSaved,
            "stopped destinations",
            status.recovery.stops,
        ),
    ];
    let unsaved = storages.into_iter().filter_map(|(code, what, storage)| {
        let reason = match storage {
            MappingStorage::Saved => return None,
            MappingStorage::Saving => format!("the disk is slow to save the {what}"),
            MappingStorage::Failed | MappingStorage::Disabled => {
                format!("a restart would lose the {what}")
            }
        };
        let severity = if code == AlarmCode::StopsNotSaved && storage == MappingStorage::Failed {
            Severity::Critical
        } else {
            Severity::Warning
        };
        Some(program(code, severity, reason))
    });
    found.extend(unsaved);
    found.extend(status.destinations.iter().filter_map(|destination| {
        // A listener may simply be waiting for its first receiver.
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
    fn follows_both_storage_failures_until_each_recovers() {
        let mut status = EngineStatus {
            program_id: "pgm1".into(),
            uptime_ms: 0,
            delays: Default::default(),
            output_buffer: Default::default(),
            contingency_mode: Default::default(),
            ingest_health: IngestHealth::Locked,
            liveness: Default::default(),
            input_sync: Default::default(),
            destinations: vec![],
            audio_peak_dbfs: vec![],
            audio_mapping: crate::audio_mapping::AudioMappingStatus {
                storage: MappingStorage::Failed,
                revision: String::new(),
                destinations: vec![],
            },
            recovery: Default::default(),
            input_srt: None,
            alarms: vec![],
        };
        status.recovery.stops = MappingStorage::Failed;
        let mut book = AlarmBook::default();
        book.update(0, conditions(&status, 0));
        let raised = book.update(1_000, conditions(&status, 1_000));
        assert_eq!(raised.len(), 2);
        let active = book.active();
        assert_eq!(active.len(), 2);
        assert_eq!(active[0].code, AlarmCode::StateNotSaved);
        assert_eq!(active[0].severity, Severity::Warning);
        assert_eq!(active[1].code, AlarmCode::StopsNotSaved);
        assert_eq!(active[1].severity, Severity::Critical);

        for (first, second) in [
            (AlarmCode::StateNotSaved, AlarmCode::StopsNotSaved),
            (AlarmCode::StopsNotSaved, AlarmCode::StateNotSaved),
        ] {
            let mut book = AlarmBook::default();
            status.audio_mapping.storage = MappingStorage::Failed;
            status.recovery.stops = MappingStorage::Failed;
            book.update(0, conditions(&status, 0));
            book.update(1_000, conditions(&status, 1_000));
            if first == AlarmCode::StateNotSaved {
                status.audio_mapping.storage = MappingStorage::Saved;
            } else {
                status.recovery.stops = MappingStorage::Saved;
            }
            assert!(book.update(2_000, conditions(&status, 2_000)).is_empty());
            let cleared = book.update(4_000, conditions(&status, 4_000));
            assert!(
                matches!(&cleared[..], [AlarmChange::Cleared { alarm, .. }] if alarm.code == first)
            );
            assert_eq!(book.active().len(), 1);
            assert_eq!(book.active()[0].code, second);

            status.audio_mapping.storage = MappingStorage::Saved;
            status.recovery.stops = MappingStorage::Saved;
            let cleared = book.update(7_000, conditions(&status, 7_000));
            assert!(
                matches!(&cleared[..], [AlarmChange::Cleared { alarm, .. }] if alarm.code == second)
            );
            assert!(book.active().is_empty());
        }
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
