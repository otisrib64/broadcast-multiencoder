//! Place raw pictures on the program frame grid and retime encoded units for delivery.
//! DTS tells the decoder when to decode a unit. PTS tells it when to present it.
//! Both use signed nanoseconds. A keyframe lets a decoder start without earlier pictures.

use bme_core::FrameRate;

pub const NS_PER_MS: i64 = 1_000_000;
/// Added to every timestamp so B-frame DTS and AAC priming never go negative.
pub const TIMELINE_ORIGIN_NS: i64 = 1_000 * NS_PER_MS;

/// Two times for one encoded picture or audio frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    /// When to present the picture or play the sound, in nanoseconds.
    pub pts: i64,
    /// When to decode the unit, in nanoseconds. May precede presentation.
    pub dts: i64,
}

impl Stamp {
    /// Move both times by the same signed number of nanoseconds to preserve their spacing.
    pub fn shifted(self, by: i64) -> Self {
        Self {
            pts: self.pts + by,
            dts: self.dts + by,
        }
    }
}

/// Fan-out decision for one encoded unit after applying the stream delay.
#[derive(Debug, PartialEq, Eq)]
pub enum Retimed {
    Emit(Stamp),
    /// The timeline has not passed what was already sent.
    TooEarly,
    /// Not decodable without a keyframe.
    NeedsKeyframe,
}

/// Maintain strictly increasing decode times for a single encoded stream.
pub struct Retimer {
    /// Fixed encoder correction (AAC priming is negative; video is zero).
    correction_ns: i64,
    /// Only video needs a keyframe to resume; every AAC frame is independent.
    needs_keyframe_to_resume: bool,
    delay_ns: i64,
    last_dts: Option<i64>,
    awaiting_keyframe: bool,
}

impl Retimer {
    /// Start video waiting for a keyframe with the configured delay in milliseconds.
    pub fn video(delay_ms: u32) -> Self {
        Self::new(0, true, delay_ms)
    }

    /// Subtract the AAC encoder’s priming delay (leading warmup samples in
    /// nanoseconds) before adding delay.
    pub fn audio(priming_ns: i64, delay_ms: u32) -> Self {
        Self::new(-priming_ns, false, delay_ms)
    }

    fn new(correction_ns: i64, needs_keyframe_to_resume: bool, delay_ms: u32) -> Self {
        Self {
            correction_ns,
            needs_keyframe_to_resume,
            delay_ns: i64::from(delay_ms) * NS_PER_MS,
            last_dts: None,
            awaiting_keyframe: needs_keyframe_to_resume,
        }
    }

    /// Apply a new delay to subsequent units without forgetting the last decode time.
    pub fn set_delay_ms(&mut self, delay_ms: u32) {
        self.delay_ns = i64::from(delay_ms) * NS_PER_MS;
    }

    /// Decode time of the last emitted unit in nanoseconds, or None before the first.
    pub fn last_dts(&self) -> Option<i64> {
        self.last_dts
    }

    /// A longer delay leaves a forward gap. A shorter one drops units until the
    /// new timeline passes the last DTS already sent. Video then needs a keyframe.
    pub fn retime(&mut self, stamp: Stamp, is_keyframe: bool) -> Retimed {
        let out = stamp.shifted(TIMELINE_ORIGIN_NS + self.correction_ns + self.delay_ns);
        if self.last_dts.is_some_and(|last| out.dts <= last) {
            self.awaiting_keyframe = self.needs_keyframe_to_resume;
            return Retimed::TooEarly;
        }
        if self.awaiting_keyframe && !is_keyframe {
            return Retimed::NeedsKeyframe;
        }
        self.awaiting_keyframe = false;
        self.last_dts = Some(out.dts);
        Retimed::Emit(out)
    }
}

/// Phase deviation tolerated before a frame is reassigned to another slot. Above
/// 0.5 so that timestamp jitter at a slot boundary never causes repeat/drop judder.
const FRAME_LOCK_HYSTERESIS: f64 = 0.75;

/// A frame on the program's grid.
pub struct LockedFrame {
    /// Midpoint of the selected slot in program nanoseconds.
    pub at_ns: i64,
    /// Slot start minus input time. The timestamp sent to the compositor uses the midpoint.
    pub shift_ns: i64,
    /// Exactly one slot stayed empty (`slot == last + 2`), so the previous frame was
    /// shown twice. Larger gaps are treated as outages, not drift repeats.
    pub follows_repeat: bool,
}

/// Frame synchronizer: locks input frames onto the program's nominal frame grid.
///
/// Phase error is at most half a frame at lock time. A sender clock drifting past
/// the hysteresis slips exactly one frame, as a hardware frame sync does.
pub struct FrameLock {
    rate: FrameRate,
    last: Option<(i64, i64)>,
}

impl FrameLock {
    /// Start an empty grid at the program rate in frames per second (`num` > 0).
    pub fn new(rate: FrameRate) -> Self {
        Self { rate, last: None }
    }

    fn period_ns(&self) -> f64 {
        f64::from(self.rate.den) * 1e9 / f64::from(self.rate.num)
    }

    /// Middle of the slot, so the compositor's interval test is never on an edge.
    fn slot_time_ns(&self, slot: i64) -> i64 {
        let half_periods = i128::from(2 * slot + 1);
        let den = i128::from(self.rate.den) * 1_000_000_000;
        (half_periods * den / (2 * i128::from(self.rate.num))) as i64
    }

    /// Presentation time for a frame, or `None` if its slot is already taken.
    pub fn lock(&mut self, running_time_ns: i64) -> Option<LockedFrame> {
        let ideal = running_time_ns as f64 / self.period_ns();
        let continued = self.last.map(|(slot, at)| {
            slot + ((running_time_ns - at) as f64 / self.period_ns()).round() as i64
        });
        let slot = continued
            .filter(|&slot| (ideal - slot as f64).abs() <= FRAME_LOCK_HYSTERESIS)
            .unwrap_or_else(|| ideal.round() as i64);
        let previous = self.last.map(|(last, _)| last);
        if previous.is_some_and(|last| slot <= last) {
            return None;
        }
        self.last = Some((slot, running_time_ns));
        Some(LockedFrame {
            at_ns: self.slot_time_ns(slot),
            shift_ns: ((slot as f64 - ideal) * self.period_ns()).round() as i64,
            follows_repeat: previous.is_some_and(|last| slot == last + 2),
        })
    }
}

/// Stop a congested destination until its queues drain and a keyframe arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    AwaitingKeyframe,
    Open,
}

/// Only a keyframe can reopen a destination. Delta frames depend on other pictures.
pub enum UnitKind {
    Keyframe,
    DeltaFrame,
    Audio,
}

/// Queue level at which a slow destination stops receiving.
pub const CONGESTED_LEVEL_NS: i64 = 2_000 * NS_PER_MS;
/// Level it must drain to before a keyframe may reopen the gate.
const DRAINED_LEVEL_NS: i64 = 500 * NS_PER_MS;

impl Gate {
    /// Whether the queue level can change the answer to this unit. A closed gate refuses all but
    /// a keyframe at any level.
    pub fn depends_on_level(self, unit: &UnitKind) -> bool {
        self == Self::Open || matches!(unit, UnitKind::Keyframe)
    }

    /// Returns whether to admit the unit given the destination's queued video duration.
    /// `destination.rs` also substitutes `CONGESTED_LEVEL_NS` when total queued bytes
    /// across all streams reach 64 MiB.
    pub fn admit(&mut self, unit: &UnitKind, queued_ns: i64) -> bool {
        if queued_ns >= CONGESTED_LEVEL_NS {
            *self = Self::AwaitingKeyframe;
        }
        let reopens = matches!(unit, UnitKind::Keyframe) && queued_ns <= DRAINED_LEVEL_NS;
        if *self == Self::AwaitingKeyframe && reopens {
            *self = Self::Open;
        }
        *self == Self::Open
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: i64 = 20 * NS_PER_MS;

    fn at(ms: i64) -> Stamp {
        Stamp {
            pts: ms * NS_PER_MS,
            dts: ms * NS_PER_MS,
        }
    }

    fn feed(r: &mut Retimer, from: i64, to: i64, gop: i64) -> Vec<(i64, bool)> {
        (from..to)
            .filter_map(|n| {
                let key = n % gop == 0;
                let stamp = Stamp {
                    pts: n * FRAME,
                    dts: n * FRAME,
                };
                match r.retime(stamp, key) {
                    Retimed::Emit(out) => Some((out.dts, key)),
                    Retimed::TooEarly | Retimed::NeedsKeyframe => None,
                }
            })
            .collect()
    }

    #[test]
    fn starts_video_on_a_keyframe() {
        let out = feed(&mut Retimer::video(0), 3, 25, 10);
        assert!(out[0].1);
        assert_eq!(out.len(), 15);
    }

    #[test]
    fn keeps_dts_monotonic_across_live_delay_changes() {
        for (before, after) in [(0, 500), (500, 0), (300, 280), (0, 10_000)] {
            let mut r = Retimer::video(before);
            let mut out = feed(&mut r, 0, 100, 50);
            r.set_delay_ms(after);
            let resumed = feed(&mut r, 100, 800, 50);
            let shrank = after < before;
            assert_eq!(resumed[0].1, shrank || 100 % 50 == 0);
            out.extend(resumed);
            assert!(out.windows(2).all(|w| w[0].0 < w[1].0), "{before}->{after}");
        }
    }

    #[test]
    fn removes_aac_priming_and_never_goes_negative() {
        let mut r = Retimer::audio(21_333_333, 0);
        let Retimed::Emit(first) = r.retime(at(0), true) else {
            panic!("first audio unit must be emitted");
        };
        assert_eq!(first.pts, TIMELINE_ORIGIN_NS - 21_333_333);
        assert!(first.pts > 0);
    }

    #[test]
    fn drops_whole_gop_tails_when_congested() {
        let mut gate = Gate::AwaitingKeyframe;
        assert!(!gate.admit(&UnitKind::Audio, 0));
        assert!(!gate.admit(&UnitKind::DeltaFrame, 0));
        assert!(gate.admit(&UnitKind::Keyframe, 0));
        assert!(gate.admit(&UnitKind::DeltaFrame, CONGESTED_LEVEL_NS - 1));
        assert!(!gate.admit(&UnitKind::DeltaFrame, CONGESTED_LEVEL_NS));
        assert!(
            !gate.admit(&UnitKind::DeltaFrame, 0),
            "a drained queue is not enough"
        );
        assert!(!gate.admit(&UnitKind::Keyframe, CONGESTED_LEVEL_NS - 1));
        assert!(gate.admit(&UnitKind::Keyframe, 0));
        assert!(gate.admit(&UnitKind::Audio, 0));
    }

    #[test]
    fn needs_no_level_to_refuse_a_unit_at_a_closed_gate() {
        for unit in [UnitKind::Audio, UnitKind::DeltaFrame] {
            assert!(!Gate::AwaitingKeyframe.depends_on_level(&unit));
            for level in [0, DRAINED_LEVEL_NS, CONGESTED_LEVEL_NS] {
                let mut gate = Gate::AwaitingKeyframe;
                assert!(!gate.admit(&unit, level));
                assert_eq!(gate, Gate::AwaitingKeyframe);
            }
        }
        assert!(Gate::AwaitingKeyframe.depends_on_level(&UnitKind::Keyframe));
        assert!(Gate::Open.depends_on_level(&UnitKind::Audio));
    }

    const P5994: FrameRate = FrameRate::new(60_000, 1001);

    /// Slots assigned to `count` frames of a sender with the given phase, jitter, and drift.
    fn locked_slots(phase: f64, jitter_ns: i64, drift_ppm: f64, count: i64) -> Vec<i64> {
        let mut lock = FrameLock::new(P5994);
        let period = lock.period_ns();
        (0..count)
            .filter_map(|n| {
                let ideal = (n as f64 + phase) * period * (1.0 + drift_ppm / 1e6);
                let jitter = if n % 2 == 0 { jitter_ns } else { -jitter_ns };
                lock.lock(ideal as i64 + jitter)
            })
            .map(|frame| (frame.at_ns as f64 / period).floor() as i64)
            .collect()
    }

    #[test]
    fn frame_lock_never_repeats_or_drops_at_a_boundary_phase() {
        for phase in [100.0, 100.49, 100.5, 100.51, 100.999] {
            let slots = locked_slots(phase, 1_000_000, 0.0, 5_000);
            assert_eq!(slots.len(), 5_000, "phase {phase}");
            assert!(slots.windows(2).all(|w| w[1] == w[0] + 1), "phase {phase}");
        }
    }

    #[test]
    fn frame_lock_slips_single_frames_under_clock_drift() {
        // 100 ppm over 100 000 frames is 10 frames.
        for (ppm, expected) in [(100.0, 10i64), (-100.0, -10)] {
            let slots = locked_slots(100.0, 300_000, ppm, 100_000);
            let slips = slots.windows(2).filter(|w| w[1] != w[0] + 1).count() as i64;
            let dropped = 100_000 - slots.len() as i64;
            assert!(slots.windows(2).all(|w| (1..=2).contains(&(w[1] - w[0]))));
            assert!(
                (slips - dropped - expected).abs() <= 1,
                "{ppm}: {slips} {dropped}"
            );
        }
    }

    #[test]
    fn frame_lock_bounds_phase_error_after_an_outage() {
        let mut lock = FrameLock::new(P5994);
        let period = lock.period_ns();
        for start in [0.0, 1_000.3, 5_000.8] {
            for n in 0..50 {
                let at = ((start + n as f64) * period) as i64;
                let shown = lock.lock(at).expect("slot is free");
                let shown = shown.at_ns as f64 - period / 2.0;
                assert!((shown - at as f64).abs() <= period * FRAME_LOCK_HYSTERESIS + 2.0);
            }
        }
    }
}
