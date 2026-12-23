//! One clock and one base time for every pipeline of the program, so running time
//! means the same instant in ingest, program, and any later ingest session.

use gstreamer as gst;
use gstreamer::prelude::*;

#[derive(Clone)]
pub struct ProgramClock {
    clock: gst::Clock,
    base: gst::ClockTime,
}

impl ProgramClock {
    pub fn start() -> Self {
        let clock = gst::SystemClock::obtain();
        let base = clock.time();
        Self { clock, base }
    }

    pub fn attach(&self, pipeline: &gst::Pipeline) {
        pipeline.use_clock(Some(&self.clock));
        pipeline.set_start_time(gst::ClockTime::NONE);
        pipeline.set_base_time(self.base);
    }

    /// Nanoseconds since the engine started.
    pub fn now_ns(&self) -> i64 {
        i64::try_from(self.clock.time().saturating_sub(self.base).nseconds()).unwrap_or(i64::MAX)
    }

    pub fn now_ms(&self) -> u64 {
        self.clock.time().saturating_sub(self.base).mseconds()
    }
}

/// Signed running time of a sample timestamp (B-frame DTS may precede its segment).
pub fn running_time_ns(sample: &gst::SampleRef, at: gst::ClockTime) -> Option<i64> {
    let segment = sample.segment()?.downcast_ref::<gst::ClockTime>()?;
    match segment.to_running_time_full(at)? {
        gst::Signed::Positive(t) => i64::try_from(t.nseconds()).ok(),
        gst::Signed::Negative(t) => i64::try_from(t.nseconds()).ok().map(|ns| -ns),
    }
}
