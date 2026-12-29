//! Pure failover/recovery state machine with confirmation hysteresis.
//!
//! Decides *what* is on air (live, freeze or slate). Applying the decision to the
//! compositor and audio mixer pads is the program pipeline's job.

use std::collections::VecDeque;

use bme_core::config::{ContingencyConfig, FreezeConfig, RecoveryMode};
use bme_core::ContingencyMode;

/// A gap longer than this restarts the recovery confirmation window.
const CONTINUITY_GAP_MS: u64 = 250;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnAir {
    Live,
    Freeze,
    Slate,
}

pub struct Contingency {
    failover_confirm_ms: u64,
    recovery_confirm_ms: u64,
    recovery: RecoveryMode,
    mode: ContingencyMode,
    automatic: OnAir,
    freeze: Option<FreezeConfig>,
    returning_frames: usize,
    last_frame_ms: Option<u64>,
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
            freeze: cfg.freeze,
            returning_frames: 0,
            last_frame_ms: None,
            healthy_since_ms: None,
        }
    }

    pub fn mode(&self) -> ContingencyMode {
        self.mode
    }

    pub fn set_mode(&mut self, mode: ContingencyMode) {
        self.mode = mode;
    }

    pub fn reset_recovery(&mut self) {
        self.returning_frames = 0;
        self.healthy_since_ms = None;
    }

    /// Count distinct input frames, never supervisor ticks or compositor repeats.
    pub fn accept_frame(&mut self, now_ms: u64) -> bool {
        if self
            .last_frame_ms
            .is_none_or(|last| now_ms.saturating_sub(last) >= self.continuity_gap_ms())
        {
            self.reset_recovery();
        }
        self.last_frame_ms = Some(now_ms);
        self.healthy_since_ms.get_or_insert(now_ms);
        let Some(freeze) = self.freeze else {
            return true;
        };
        if self.automatic != OnAir::Freeze {
            return true;
        }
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

    fn continuity_gap_ms(&self) -> u64 {
        CONTINUITY_GAP_MS.min(self.failover_confirm_ms)
    }

    pub fn tick(&mut self, now_ms: u64) -> OnAir {
        let age = self.last_frame_ms.map(|at| now_ms.saturating_sub(at));
        if age.is_none_or(|age| age >= self.continuity_gap_ms()) {
            self.reset_recovery();
        }

        self.automatic = match self.automatic {
            OnAir::Live if age.is_none_or(|age| age >= self.failover_confirm_ms) => {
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
            if self.automatic == OnAir::Live && self.healthy_since_ms.is_some() {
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
    common: OnAir,
    cuts: VecDeque<Cut>,
    video_ns: i64,
    audio_ns: Option<i64>,
}

struct Cut {
    after_ns: i64,
    target: OnAir,
}

impl AirSwitch {
    pub fn new(on_air: OnAir, has_audio: bool) -> Self {
        Self {
            common: on_air,
            cuts: VecDeque::new(),
            video_ns: 0,
            audio_ns: has_audio.then_some(0),
        }
    }

    fn latest(&self) -> OnAir {
        self.cuts.back().map_or(self.common, |cut| cut.target)
    }

    /// Only a cut neither mixer has used can still be replaced.
    pub fn request(&mut self, target: OnAir) {
        if self.latest() == target {
            return;
        }
        let after_ns = self.video_ns.max(self.audio_ns.unwrap_or(0));
        if self.cuts.back().is_some_and(|cut| cut.after_ns == after_ns) {
            self.cuts.pop_back();
        }
        if self.latest() != target {
            self.cuts.push_back(Cut { after_ns, target });
        }
    }

    /// Each mixer advances monotonically. Retire a cut once both have crossed it.
    pub fn advance(&mut self, medium: Medium, position_ns: i64) -> OnAir {
        match medium {
            Medium::Video => self.video_ns = position_ns,
            Medium::Audio => self.audio_ns = Some(position_ns),
        }
        let through = self.video_ns.min(self.audio_ns.unwrap_or(self.video_ns));
        while let Some(cut) = self.cuts.pop_front_if(|cut| cut.after_ns < through) {
            self.common = cut.target;
        }
        if position_ns == through {
            return self.common;
        }
        self.cuts
            .iter()
            .rev()
            .find(|cut| cut.after_ns < position_ns)
            .map_or(self.common, |cut| cut.target)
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

    /// Runs with frames arriving every tick inside `[from, to)`.
    fn run(m: &mut Contingency, from: u64, to: u64) -> OnAir {
        let mut state = OnAir::Slate;
        for now in (from..to).step_by(20) {
            m.accept_frame(now);
            state = m.tick(now);
        }
        state
    }

    #[test]
    fn waits_for_fresh_frames_after_explicit_signal_loss() {
        let mut m = machine(RecoveryMode::Automatic);
        m.recovery_confirm_ms = 100;
        m.accept_frame(0);
        m.reset_recovery();
        assert_eq!(m.tick(20), OnAir::Slate);
        assert_eq!(m.tick(120), OnAir::Slate);
        m.accept_frame(140);
        assert_eq!(m.tick(160), OnAir::Slate);
        m.accept_frame(240);
        assert_eq!(m.tick(240), OnAir::Live);
    }

    #[test]
    fn detects_a_gap_even_if_no_supervisor_tick_falls_inside_it() {
        let mut m = machine(RecoveryMode::Automatic);
        run(&mut m, 0, 2900);
        m.accept_frame(3130);
        assert_eq!(m.tick(3130), OnAir::Slate);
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
            machine.accept_frame(0);
            assert_eq!(machine.tick(1000), OnAir::Freeze);
            if count > 1 {
                assert!(!machine.accept_frame(1100));
            }
            for n in 1..count {
                let now = 2000 + n as u64 * 20;
                assert!(!machine.accept_frame(now));
                assert_eq!(machine.tick(now), OnAir::Freeze);
            }
            let now = 2000 + count as u64 * 20;
            assert!(machine.accept_frame(now));
            assert_eq!(machine.tick(now), OnAir::Live);
        }
    }

    #[test]
    fn requires_confirmation_windows_in_both_directions() {
        let mut m = machine(RecoveryMode::Automatic);
        assert_eq!(m.tick(0), OnAir::Slate);
        assert_eq!(run(&mut m, 0, 3000), OnAir::Slate);
        assert_eq!(run(&mut m, 3000, 3100), OnAir::Live);
        assert_eq!(m.tick(3900), OnAir::Live, "outage below failover window");
        assert_eq!(m.tick(4080), OnAir::Slate);
    }

    #[test]
    fn restarts_recovery_window_when_input_flaps() {
        let mut m = machine(RecoveryMode::Automatic);
        run(&mut m, 0, 2900);
        m.tick(3300);
        assert_eq!(run(&mut m, 3400, 6300), OnAir::Slate);
        assert_eq!(run(&mut m, 6300, 6500), OnAir::Live);
    }

    #[test]
    fn keeps_slate_until_operator_releases_in_manual_recovery() {
        let mut m = machine(RecoveryMode::Manual);
        assert_eq!(run(&mut m, 0, 60_000), OnAir::Slate);
        m.set_mode(ContingencyMode::ForceLive);
        m.accept_frame(60_000);
        assert_eq!(m.tick(60_000), OnAir::Live);
        assert_eq!(m.mode(), ContingencyMode::Auto);
        assert_eq!(m.tick(62_000), OnAir::Slate);
    }

    #[test]
    fn obeys_operator_overrides_immediately() {
        let mut m = machine(RecoveryMode::Automatic);
        run(&mut m, 0, 4000);
        m.set_mode(ContingencyMode::ForceSlate);
        m.accept_frame(4000);
        assert_eq!(m.tick(4000), OnAir::Slate);
        m.set_mode(ContingencyMode::Auto);
        m.accept_frame(4020);
        assert_eq!(m.tick(4020), OnAir::Live);
    }

    #[test]
    fn keeps_each_cut_until_both_mixers_pass_it() {
        for (ahead, behind) in [
            (Medium::Video, Medium::Audio),
            (Medium::Audio, Medium::Video),
        ] {
            let mut switch = AirSwitch::new(OnAir::Live, true);
            switch.advance(ahead, 100);
            switch.request(OnAir::Slate);
            assert_eq!(switch.advance(ahead, 200), OnAir::Slate);
            switch.request(OnAir::Freeze);
            assert_eq!(switch.advance(ahead, 300), OnAir::Freeze);
            switch.request(OnAir::Live);
            for (at, expected) in [
                (100, OnAir::Live),
                (101, OnAir::Slate),
                (200, OnAir::Slate),
                (201, OnAir::Freeze),
                (301, OnAir::Live),
            ] {
                assert_eq!(switch.advance(behind, at), expected, "{behind:?} at {at}");
            }
        }
    }

    #[test]
    fn never_recovers_on_a_frame_that_already_timed_out() {
        let mut m = machine(RecoveryMode::Automatic);
        m.failover_confirm_ms = 100;
        m.recovery_confirm_ms = 100;
        m.accept_frame(0);
        assert_eq!(m.tick(0), OnAir::Slate);
        assert_eq!(m.tick(100), OnAir::Slate);
        m.accept_frame(120);
        assert_eq!(m.tick(120), OnAir::Slate);
        m.accept_frame(180);
        m.accept_frame(220);
        assert_eq!(m.tick(220), OnAir::Live);
        assert_eq!(m.tick(320), OnAir::Slate);
        assert_eq!(m.tick(340), OnAir::Slate);
    }

    #[test]
    fn retires_video_only_cuts_without_waiting_for_audio() {
        let mut switch = AirSwitch::new(OnAir::Live, false);
        for at in 1..=100 {
            let target = if at % 2 == 0 {
                OnAir::Live
            } else {
                OnAir::Slate
            };
            switch.request(target);
            assert_eq!(switch.advance(Medium::Video, at), target);
            assert!(switch.cuts.is_empty());
        }
    }

    #[test]
    fn cancels_a_pending_cut() {
        let mut switch = AirSwitch::new(OnAir::Live, true);
        switch.advance(Medium::Video, 100);
        switch.request(OnAir::Slate);
        switch.request(OnAir::Live);
        assert_eq!(switch.advance(Medium::Audio, 90), OnAir::Live);
    }
    #[test]
    fn switches_picture_and_sound_at_the_same_media_time() {
        let mut switch = AirSwitch::new(OnAir::Slate, true);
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
        let mut switch = AirSwitch::new(OnAir::Live, true);
        switch.advance(Medium::Video, 1_000);
        switch.request(OnAir::Slate);
        switch.advance(Medium::Audio, 2_000);
        switch.request(OnAir::Slate);
        assert_eq!(switch.advance(Medium::Video, 1_017), OnAir::Slate);
    }
}
