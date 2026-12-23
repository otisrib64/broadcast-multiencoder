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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Medium {
    Video,
    Audio,
}

/// Makes picture and sound change over at the same media time.
///
/// The video and audio mixers run ahead of the clock by different amounts, which depend on how
/// early the sender delivers each medium. Switching both "now" would cut them apart.
pub struct AirSwitch {
    before: OnAir,
    after: OnAir,
    at_ns: i64,
    video_ns: i64,
    audio_ns: i64,
}

impl AirSwitch {
    pub fn new(on_air: OnAir) -> Self {
        Self {
            before: on_air,
            after: on_air,
            at_ns: 0,
            video_ns: 0,
            audio_ns: 0,
        }
    }

    /// Schedules the change for the first instant that neither mixer has produced yet.
    pub fn request(&mut self, on_air: OnAir) {
        if on_air == self.after {
            return;
        }
        self.before = self.after;
        self.after = on_air;
        self.at_ns = self.video_ns.max(self.audio_ns) + 1;
    }

    /// Records that a mixer is about to produce `position_ns` and returns what it must show.
    pub fn advance(&mut self, medium: Medium, position_ns: i64) -> OnAir {
        match medium {
            Medium::Video => self.video_ns = position_ns,
            Medium::Audio => self.audio_ns = position_ns,
        }
        if position_ns < self.at_ns {
            self.before
        } else {
            self.after
        }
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

    #[test]
    fn switches_picture_and_sound_at_the_same_media_time() {
        let mut switch = AirSwitch::new(OnAir::Slate);
        switch.advance(Medium::Video, 1_000);
        switch.advance(Medium::Audio, 1_170);
        switch.request(OnAir::Live);

        assert_eq!(switch.advance(Medium::Video, 1_100), OnAir::Slate);
        assert_eq!(switch.advance(Medium::Audio, 1_191), OnAir::Live);
        assert_eq!(switch.advance(Medium::Video, 1_170), OnAir::Slate);
        assert_eq!(switch.advance(Medium::Video, 1_187), OnAir::Live);
    }

    #[test]
    fn repeated_requests_do_not_postpone_the_switch() {
        let mut switch = AirSwitch::new(OnAir::Live);
        switch.advance(Medium::Video, 1_000);
        switch.request(OnAir::Slate);
        switch.advance(Medium::Audio, 2_000);
        switch.request(OnAir::Slate);
        assert_eq!(switch.advance(Medium::Video, 1_017), OnAir::Slate);
    }
}
