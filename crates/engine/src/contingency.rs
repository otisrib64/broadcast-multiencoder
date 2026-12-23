//! Pure failover/recovery state machine with confirmation hysteresis.
//!
//! Decides *what* is on air (live or slate). Applying the decision to the
//! compositor and audio mixer pads is the program pipeline's job.

use bme_core::config::{ContingencyConfig, RecoveryMode};
use bme_core::ContingencyMode;

/// A gap longer than this restarts the recovery confirmation window.
const CONTINUITY_GAP_MS: u64 = 250;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnAir {
    Live,
    Slate,
}

pub struct Contingency {
    failover_confirm_ms: u64,
    recovery_confirm_ms: u64,
    recovery: RecoveryMode,
    mode: ContingencyMode,
    automatic: OnAir,
    healthy_since_ms: Option<u64>,
}

impl Contingency {
    /// Starts on the slate: live must first prove itself for the recovery window.
    pub fn new(cfg: &ContingencyConfig) -> Self {
        Self {
            failover_confirm_ms: cfg.failover_confirm_ms,
            recovery_confirm_ms: cfg.recovery_confirm_ms,
            recovery: cfg.recovery,
            mode: ContingencyMode::Auto,
            automatic: OnAir::Slate,
            healthy_since_ms: None,
        }
    }

    pub fn mode(&self) -> ContingencyMode {
        self.mode
    }

    pub fn set_mode(&mut self, mode: ContingencyMode) {
        self.mode = mode;
    }

    /// Advances to `now_ms` given the arrival time of the last input frame.
    pub fn tick(&mut self, now_ms: u64, last_frame_ms: Option<u64>) -> OnAir {
        let age = last_frame_ms.map(|at| now_ms.saturating_sub(at));
        let is_continuous = age.is_some_and(|age| age < CONTINUITY_GAP_MS);
        self.healthy_since_ms = is_continuous.then(|| self.healthy_since_ms.unwrap_or(now_ms));

        self.automatic = match self.automatic {
            OnAir::Live if age.is_none_or(|age| age >= self.failover_confirm_ms) => OnAir::Slate,
            OnAir::Slate if self.is_recovered(now_ms) => OnAir::Live,
            unchanged => unchanged,
        };
        match self.mode {
            ContingencyMode::Auto => self.automatic,
            ContingencyMode::ForceSlate => OnAir::Slate,
            ContingencyMode::ForceLive => OnAir::Live,
        }
    }

    /// With `recovery: manual`, the operator releases the slate by forcing live once.
    fn is_recovered(&self, now_ms: u64) -> bool {
        if self.recovery == RecoveryMode::Manual {
            return self.mode == ContingencyMode::ForceLive && self.healthy_since_ms.is_some();
        }
        self.healthy_since_ms
            .is_some_and(|since| now_ms - since >= self.recovery_confirm_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bme_core::config::ContingencyAudio;

    fn machine(recovery: RecoveryMode) -> Contingency {
        Contingency::new(&ContingencyConfig {
            slate: None,
            failover_confirm_ms: 1000,
            recovery_confirm_ms: 3000,
            recovery,
            audio: ContingencyAudio::Silence,
        })
    }

    /// Runs with frames arriving every tick inside `[from, to)`.
    fn run(m: &mut Contingency, from: u64, to: u64, last: Option<u64>) -> OnAir {
        let mut state = OnAir::Slate;
        for now in (from..to).step_by(20) {
            state = m.tick(now, last.or(Some(now)));
        }
        state
    }

    #[test]
    fn requires_confirmation_windows_in_both_directions() {
        let mut m = machine(RecoveryMode::Automatic);
        assert_eq!(m.tick(0, None), OnAir::Slate);
        assert_eq!(run(&mut m, 0, 3000, None), OnAir::Slate);
        assert_eq!(run(&mut m, 3000, 3100, None), OnAir::Live);
        assert_eq!(
            m.tick(3900, Some(3080)),
            OnAir::Live,
            "outage below failover window"
        );
        assert_eq!(m.tick(4080, Some(3080)), OnAir::Slate);
    }

    #[test]
    fn restarts_recovery_window_when_input_flaps() {
        let mut m = machine(RecoveryMode::Automatic);
        run(&mut m, 0, 2900, None);
        m.tick(3300, Some(2880));
        assert_eq!(run(&mut m, 3400, 6300, None), OnAir::Slate);
        assert_eq!(run(&mut m, 6300, 6500, None), OnAir::Live);
    }

    #[test]
    fn keeps_slate_until_operator_releases_in_manual_recovery() {
        let mut m = machine(RecoveryMode::Manual);
        assert_eq!(run(&mut m, 0, 60_000, None), OnAir::Slate);
        m.set_mode(ContingencyMode::ForceLive);
        assert_eq!(m.tick(60_000, Some(60_000)), OnAir::Live);
        m.set_mode(ContingencyMode::Auto);
        assert_eq!(m.tick(60_020, Some(60_020)), OnAir::Live);
    }

    #[test]
    fn obeys_operator_overrides_immediately() {
        let mut m = machine(RecoveryMode::Automatic);
        run(&mut m, 0, 4000, None);
        m.set_mode(ContingencyMode::ForceSlate);
        assert_eq!(m.tick(4000, Some(4000)), OnAir::Slate);
        m.set_mode(ContingencyMode::Auto);
        assert_eq!(m.tick(4020, Some(4020)), OnAir::Live);
    }
}
