//! Estimate lip sync from the timing corrections applied to sound and picture.
//! This measures alignment inside the program. It cannot detect a sender
//! that already stamped the wrong sound to match a picture.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

use bme_core::{InputSyncStatus, SyncLevel};

const NS_PER_MS: f64 = 1e6;
/// Half of the 40 ms lead tolerance in EBU R 37 (broadcast lip-sync standard),
/// applied symmetrically (`ATTENTION_NS` for attention, twice that for alert).
const ATTENTION_NS: i64 = 20_000_000;
/// Arrivals this uneven eat a third of the default reserve.
const UNEVEN_NS: i64 = 50_000_000;
/// An alarm stays on until the trouble has been gone for this long.
const CALM_MS: u64 = 5_000;

/// No frame or block of this sender yet.
const UNKNOWN_SHIFT: i64 = i64::MIN;

/// Written by the streaming threads, read by status and the supervisor.
pub struct SyncMeter {
    /// Presentation minus timestamp of the latest frame and of the latest audio block.
    video_shift_ns: AtomicI64,
    audio_shift_ns: AtomicI64,
    jitter_ns: AtomicI64,
    clock_jumps: AtomicU64,
    skipped_frames: AtomicU64,
    repeated_frames: AtomicU64,
}

impl Default for SyncMeter {
    fn default() -> Self {
        Self {
            video_shift_ns: AtomicI64::new(UNKNOWN_SHIFT),
            audio_shift_ns: AtomicI64::new(UNKNOWN_SHIFT),
            jitter_ns: AtomicI64::default(),
            clock_jumps: AtomicU64::default(),
            skipped_frames: AtomicU64::default(),
            repeated_frames: AtomicU64::default(),
        }
    }
}

impl SyncMeter {
    /// Clear the offset and jitter estimates while retaining cumulative counters.
    pub fn forget_shifts(&self) {
        self.video_shift_ns.store(UNKNOWN_SHIFT, Ordering::Relaxed);
        self.audio_shift_ns.store(UNKNOWN_SHIFT, Ordering::Relaxed);
        self.jitter_ns.store(0, Ordering::Relaxed);
    }

    /// Record frame grid error in nanoseconds and whether the previous frame was
    /// repeated across a single empty grid slot.
    pub fn video_shifted(&self, shift_ns: i64, repeated: bool) {
        self.video_shift_ns.store(shift_ns, Ordering::Relaxed);
        self.repeated_frames
            .fetch_add(u64::from(repeated), Ordering::Relaxed);
    }

    /// Count a frame rejected by the frame lock.
    pub fn video_skipped(&self) {
        self.skipped_frames.fetch_add(1, Ordering::Relaxed);
    }

    /// Record the latest audio timing correction in nanoseconds across all tracks.
    pub fn audio_shifted(&self, shift_ns: i64) {
        self.audio_shift_ns.store(shift_ns, Ordering::Relaxed);
    }

    /// Replace arrival jitter in nanoseconds and add only newly observed jumps.
    pub fn clock_observed(&self, jitter_ns: i64, new_jumps: u64) {
        self.jitter_ns.store(jitter_ns, Ordering::Relaxed);
        self.clock_jumps.fetch_add(new_jumps, Ordering::Relaxed);
    }

    /// Offset in nanoseconds, positive for late sound and zero until both shifts are known.
    fn offset_ns(&self) -> i64 {
        let audio = self.audio_shift_ns.load(Ordering::Relaxed);
        let video = self.video_shift_ns.load(Ordering::Relaxed);
        if audio == UNKNOWN_SHIFT || video == UNKNOWN_SHIFT {
            return 0;
        }
        audio - video
    }

    /// Report offset and jitter in milliseconds rounded to tenths, with lifetime counters.
    pub fn status(&self, level: SyncLevel) -> InputSyncStatus {
        InputSyncStatus {
            level,
            av_offset_ms: tenths_of_ms(self.offset_ns()),
            jitter_ms: tenths_of_ms(self.jitter_ns.load(Ordering::Relaxed)),
            clock_jumps_total: self.clock_jumps.load(Ordering::Relaxed),
            frames_skipped_total: self.skipped_frames.load(Ordering::Relaxed),
            frames_repeated_total: self.repeated_frames.load(Ordering::Relaxed),
        }
    }
}

fn tenths_of_ms(ns: i64) -> f64 {
    (ns as f64 / NS_PER_MS * 10.0).round() / 10.0
}

/// Raise severity immediately and require a sustained improvement before lowering it.
pub struct SyncAlarm {
    /// The frame grid limits how finely the picture timing can be corrected.
    attention_ns: i64,
    level: SyncLevel,
    calmer_since_ms: Option<u64>,
}

impl SyncAlarm {
    /// Use the larger of one program frame and 20 ms as the attention threshold.
    pub fn new(frame_ns: i64) -> Self {
        Self {
            attention_ns: ATTENTION_NS.max(frame_ns),
            level: SyncLevel::Steady,
            calmer_since_ms: None,
        }
    }

    /// Current reported severity, including any hold after a peak.
    pub fn level(&self) -> SyncLevel {
        self.level
    }

    /// Back to steady; the level, only when it changed.
    pub fn reset(&mut self) -> Option<SyncLevel> {
        let was_steady = self.level == SyncLevel::Steady;
        self.change(SyncLevel::Steady);
        (!was_steady).then_some(SyncLevel::Steady)
    }

    /// Update severity at monotonic program time `now_ms`; return the new level only
    /// when it changed.
    pub fn tick(&mut self, now_ms: u64, meter: &SyncMeter) -> Option<SyncLevel> {
        let measured = self.measure(meter);
        if measured >= self.level {
            self.calmer_since_ms = None;
            return (measured > self.level).then(|| self.change(measured));
        }
        let since_ms = *self.calmer_since_ms.get_or_insert(now_ms);
        (now_ms.saturating_sub(since_ms) >= CALM_MS).then(|| self.change(measured))
    }

    fn change(&mut self, level: SyncLevel) -> SyncLevel {
        self.calmer_since_ms = None;
        self.level = level;
        level
    }

    fn measure(&self, meter: &SyncMeter) -> SyncLevel {
        let apart_ns = meter.offset_ns().abs();
        if apart_ns >= 2 * self.attention_ns {
            return SyncLevel::Alert;
        }
        let is_uneven = meter.jitter_ns.load(Ordering::Relaxed) >= UNEVEN_NS;
        if apart_ns >= self.attention_ns || is_uneven {
            return SyncLevel::Attention;
        }
        SyncLevel::Steady
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: i64 = 1_000_000;

    fn meter(video_ms: i64, audio_ms: i64, jitter_ms: i64) -> SyncMeter {
        let meter = SyncMeter::default();
        meter.video_shifted(video_ms * MS, false);
        meter.audio_shifted(audio_ms * MS);
        meter.clock_observed(jitter_ms * MS, 0);
        meter
    }

    #[test]
    fn grades_the_distance_and_the_unevenness() {
        let cases = [
            (17, meter(8, -8, 10), SyncLevel::Steady),
            (17, meter(10, -11, 0), SyncLevel::Attention),
            (17, meter(-20, 21, 0), SyncLevel::Alert),
            (17, meter(0, 0, 50), SyncLevel::Attention),
            // At 25 fps one frame is 40 ms.
            (40, meter(-20, 15, 0), SyncLevel::Steady),
            (40, meter(-40, 41, 0), SyncLevel::Alert),
        ];
        for (index, (frame_ms, meter, expected)) in cases.iter().enumerate() {
            let mut alarm = SyncAlarm::new(frame_ms * MS);
            alarm.tick(0, meter);
            assert_eq!(alarm.level(), *expected, "case {index}");
        }
    }

    #[test]
    fn measures_a_new_sender_only_against_itself() {
        let meter = meter(300, 0, 60);
        meter.forget_shifts();
        meter.video_shifted(500 * MS, false);
        assert_eq!(meter.status(SyncLevel::Steady).av_offset_ms, 0.0);
        meter.audio_shifted(501 * MS);
        assert_eq!(meter.status(SyncLevel::Steady).av_offset_ms, 1.0);
    }

    #[test]
    fn announces_trouble_at_once_and_calm_only_after_a_while() {
        let (bad, good) = (meter(0, 50, 0), meter(0, 0, 0));
        let mut alarm = SyncAlarm::new(17 * MS);
        assert_eq!(alarm.tick(0, &bad), Some(SyncLevel::Alert));
        assert_eq!(alarm.tick(100, &bad), None);
        assert_eq!(alarm.tick(200, &good), None);
        assert_eq!(alarm.tick(3_000, &bad), None);
        assert_eq!(alarm.tick(4_000, &good), None);
        assert_eq!(alarm.tick(8_999, &good), None);
        assert_eq!(alarm.tick(9_000, &good), Some(SyncLevel::Steady));
        alarm.tick(10_000, &bad);
        alarm.reset();
        assert_eq!(alarm.level(), SyncLevel::Steady);
    }
}
