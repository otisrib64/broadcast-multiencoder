//! Choose between live video, a frozen input frame and a slate.
//! The slate is a standby picture, or black if no image was supplied.
//! The program pipeline applies the decision to the compositor and audio mixer.

use bme_core::config::{ContingencyConfig, FreezeConfig, RecoveryMode};
use bme_core::ContingencyMode;

/// A gap longer than this restarts the recovery confirmation window.
const CONTINUITY_GAP_MS: u64 = 250;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Picture selection requested for the program mix.
pub enum OnAir {
    Live,
    Freeze,
    Slate,
}

/// Keep automatic recovery progress separate from the operator override.
pub struct Contingency {
    failover_confirm_ms: u64,
    recovery_confirm_ms: u64,
    recovery: RecoveryMode,
    mode: ContingencyMode,
    automatic: OnAir,
    freeze: Option<FreezeConfig>,
    returning_frames: usize,
    last_return_ms: Option<u64>,
    healthy_since_ms: Option<u64>,
}

impl Contingency {
    /// Starts on the slate: live must first prove itself for the recovery window
    /// (and, with `recovery: manual`, wait for an operator `ForceLive`).
    pub fn new(cfg: &ContingencyConfig) -> Self {
        Self {
            failover_confirm_ms: cfg.failover_confirm_ms,
            recovery_confirm_ms: cfg.recovery_confirm_ms,
            recovery: cfg.recovery,
            mode: ContingencyMode::Auto,
            automatic: OnAir::Slate,
            freeze: cfg.freeze,
            returning_frames: 0,
            last_return_ms: None,
            healthy_since_ms: None,
        }
    }

    /// Current operator override or automatic control.
    pub fn mode(&self) -> ContingencyMode {
        self.mode
    }

    /// Set the override without restarting automatic confirmation. With
    /// `recovery: manual`, `ForceLive` releases slate/freeze once input is healthy
    /// and resets `mode` to `Auto` once live is continuous; if input is absent,
    /// output stays on `automatic`.
    pub fn set_mode(&mut self, mode: ContingencyMode) {
        self.mode = mode;
    }

    /// Discard continuity evidence after a signal or format break.
    pub fn reset_recovery(&mut self) {
        self.last_return_ms = None;
        self.healthy_since_ms = None;
    }

    /// Never longer than the failover: a gap that takes the input off air cannot count as healthy.
    fn continuity_gap_ms(&self) -> u64 {
        CONTINUITY_GAP_MS.min(self.failover_confirm_ms)
    }

    /// Count distinct input frames, never supervisor ticks or compositor repeats.
    /// False holds the freeze while recovery is unconfirmed.
    pub fn accept_frame(&mut self, now_ms: u64) -> bool {
        let Some(freeze) = self.freeze else {
            return true;
        };
        if self.automatic != OnAir::Freeze {
            return true;
        }
        let gap = self.continuity_gap_ms();
        if self
            .last_return_ms
            .is_none_or(|last| now_ms.saturating_sub(last) >= gap)
        {
            self.returning_frames = 0;
        }
        self.last_return_ms = Some(now_ms);
        self.returning_frames += 1;
        let ready = self.returning_frames >= freeze.recovery_frames;
        if self.mode == ContingencyMode::ForceLive
            || (ready && self.recovery == RecoveryMode::Automatic)
        {
            self.automatic = OnAir::Live;
            return true;
        }
        false
    }

    /// Supervisor decision in program milliseconds. Pass `None` for `last_frame_ms`
    /// before any picture has been accepted.
    pub fn tick(&mut self, now_ms: u64, last_frame_ms: Option<u64>) -> OnAir {
        let age = last_frame_ms.map(|at| now_ms.saturating_sub(at));
        let is_continuous = age.is_some_and(|age| age < self.continuity_gap_ms());
        self.healthy_since_ms = is_continuous.then(|| self.healthy_since_ms.unwrap_or(now_ms));

        self.automatic = match self.automatic {
            OnAir::Live if age.is_none_or(|age| age >= self.failover_confirm_ms) => {
                self.last_return_ms = None;
                if self.freeze.is_some() {
                    OnAir::Freeze
                } else {
                    OnAir::Slate
                }
            }
            OnAir::Slate if self.is_recovered(now_ms) => OnAir::Live,
            unchanged => unchanged,
        };
        if self.recovery == RecoveryMode::Manual && self.mode == ContingencyMode::ForceLive {
            if self.automatic == OnAir::Live && is_continuous {
                self.mode = ContingencyMode::Auto;
            }
            return self.automatic;
        }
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
            .is_some_and(|since| now_ms.saturating_sub(since) >= self.recovery_confirm_ms)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Identifies which mixer is reporting its next output position.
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
    /// Start both mixers on the same selection at program time zero.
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
        // Reversed before both changed over, the slower one never shows the cancelled state.
        if self.video_ns.min(self.audio_ns) >= self.at_ns {
            self.before = self.after;
        }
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
            freeze: None,
            slate: None,
            failover_confirm_ms: 1000,
            recovery_confirm_ms: 3000,
            recovery,
            audio: ContingencyAudio::Silence,
        })
    }

    /// Runs over ticks in `[from, to)`; uses `last` when `Some(_)`, or simulates frames arriving at every tick when `None`.
    fn run(m: &mut Contingency, from: u64, to: u64, last: Option<u64>) -> OnAir {
        let mut state = OnAir::Slate;
        for now in (from..to).step_by(20) {
            state = m.tick(now, last.or(Some(now)));
        }
        state
    }

    #[test]
    fn counts_only_consecutive_frames_after_loss() {
        for count in 1..=10 {
            let mut machine = machine(RecoveryMode::Automatic);
            machine.freeze = Some(FreezeConfig {
                frame: 2,
                recovery_frames: count,
            });
            machine.automatic = OnAir::Live;
            assert_eq!(machine.tick(1000, Some(0)), OnAir::Freeze);
            if count > 1 {
                assert!(!machine.accept_frame(1100));
            }
            for n in 1..count {
                let now = 2000 + n as u64 * 20;
                assert!(!machine.accept_frame(now));
                assert_eq!(machine.tick(now, Some(now)), OnAir::Freeze);
            }
            let now = 2000 + count as u64 * 20;
            assert!(machine.accept_frame(now));
            assert_eq!(machine.tick(now, Some(now)), OnAir::Live);
        }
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
    fn stays_on_the_slate_when_the_failover_is_shorter_than_the_continuity_gap() {
        let mut m = machine(RecoveryMode::Automatic);
        m.failover_confirm_ms = 100;
        assert_eq!(run(&mut m, 0, 5_000, None), OnAir::Live);
        for now in (5_080..5_400).step_by(20) {
            assert_eq!(m.tick(now, Some(4_980)), OnAir::Slate, "at {now}");
        }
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
        assert_eq!(m.mode(), ContingencyMode::Auto);
        assert_eq!(m.tick(62_000, Some(60_000)), OnAir::Slate);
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
    fn cancels_a_pending_cut() {
        let mut switch = AirSwitch::new(OnAir::Live);
        switch.advance(Medium::Video, 100);
        switch.request(OnAir::Slate);
        switch.request(OnAir::Live);
        assert_eq!(switch.advance(Medium::Audio, 90), OnAir::Live);
    }

    #[test]
    fn never_shows_a_cut_that_was_reversed_before_the_picture_got_there() {
        let mut switch = AirSwitch::new(OnAir::Slate);
        switch.advance(Medium::Video, 1_000);
        switch.advance(Medium::Audio, 1_170);
        switch.request(OnAir::Live);
        assert_eq!(switch.advance(Medium::Audio, 1_200), OnAir::Live);
        switch.request(OnAir::Slate);
        for at_ns in [1_117, 1_180, 1_300] {
            assert_eq!(switch.advance(Medium::Video, at_ns), OnAir::Slate);
        }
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
