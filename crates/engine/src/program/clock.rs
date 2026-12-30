//! One clock and base time for the input and program pipelines. Running time
//! means the same instant in ingest, program, and any later ingest session.

use gstreamer as gst;
use gstreamer::prelude::*;

/// Shared time origin that survives an input reconnect.
#[derive(Clone)]
pub struct ProgramClock {
    clock: gst::Clock,
    base: gst::ClockTime,
}

impl ProgramClock {
    /// Take the current system clock reading as program time zero.
    pub fn start() -> Self {
        let clock = gst::SystemClock::obtain();
        let base = clock.time();
        Self { clock, base }
    }

    /// Set the clock and origin before playback so the pipeline keeps program time.
    pub fn attach(&self, pipeline: &gst::Pipeline) {
        pipeline.use_clock(Some(&self.clock));
        // Keep running time anchored to `base` instead of resetting to zero on PLAY.
        pipeline.set_start_time(gst::ClockTime::NONE);
        pipeline.set_base_time(self.base);
    }

    /// Nanoseconds since the engine started.
    pub fn now_ns(&self) -> i64 {
        i64::try_from(self.clock.time().saturating_sub(self.base).nseconds()).unwrap_or(i64::MAX)
    }

    /// Whole milliseconds since this clock started.
    pub fn now_ms(&self) -> u64 {
        self.clock.time().saturating_sub(self.base).mseconds()
    }
}

/// Convert through the sample’s time segment. Reordered pictures can have a
/// decoding timestamp (DTS) before the segment starts. Return None without
/// a usable segment or if the result does not fit signed nanoseconds.
pub fn running_time_ns(sample: &gst::SampleRef, at: gst::ClockTime) -> Option<i64> {
    let segment = sample.segment()?.downcast_ref::<gst::ClockTime>()?;
    match segment.to_running_time_full(at)? {
        gst::Signed::Positive(t) => i64::try_from(t.nseconds()).ok(),
        gst::Signed::Negative(t) => i64::try_from(t.nseconds()).ok().map(|ns| -ns),
    }
}
