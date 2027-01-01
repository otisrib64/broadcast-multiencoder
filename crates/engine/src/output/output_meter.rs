//! Measure arrival variation as fan-out schedules encoded pictures and sound.
//! Margin excludes the operator’s separate audio and video delays. A negative
//! value with buffering enabled means the pacing allowance ran out.

use std::collections::HashMap;
use std::sync::Mutex;

use bme_core::{OutputBufferConfig, OutputBufferStatus};

use crate::program::pipeline::{lock, StreamKey};
use crate::program::timeline::NS_PER_MS;

/// Starting an encoder takes longer than any later frame.
const WARM_UP_NS: i64 = 5_000 * NS_PER_MS;
// Two alternating halves give a 30–60 s rolling window for swing.
const HALF_WINDOW_NS: i64 = 30_000 * NS_PER_MS;
const LOG_INTERVAL_NS: i64 = 10_000 * NS_PER_MS;
/// About a second at 60 fps.
const HOLDING_SMOOTHING: f64 = 1.0 / 60.0;

/// One encoded unit at scheduling time.
pub struct Arrival {
    /// Program running time when the scheduler handles this unit.
    pub now_ns: i64,
    pub stream: StreamKey,
    /// Target time minus arrival and the medium’s extra delay, in nanoseconds.
    pub margin_ns: i64,
    /// Only paced streams contribute to holding time, minimum margin and late counts.
    pub is_buffered: bool,
}

/// Least and most time left among some units.
#[derive(Clone, Copy)]
struct Span {
    least_ns: i64,
    most_ns: i64,
}

impl Span {
    fn including(span: Option<Self>, other: Self) -> Self {
        span.map_or(other, |span| Self {
            least_ns: span.least_ns.min(other.least_ns),
            most_ns: span.most_ns.max(other.most_ns),
        })
    }

    fn width_ns(self) -> i64 {
        self.most_ns - self.least_ns
    }
}

/// Streams take different times to encode, so each one is compared only with itself.
#[derive(Default)]
struct Windows {
    started_ns: i64,
    current: HashMap<StreamKey, Span>,
    previous: HashMap<StreamKey, Span>,
}

impl Windows {
    /// Returns the swing of this stream. That of the others cannot grow by it.
    fn include(&mut self, arrival: &Arrival) -> i64 {
        if arrival.now_ns - self.started_ns >= HALF_WINDOW_NS {
            self.previous = std::mem::take(&mut self.current);
            self.started_ns = arrival.now_ns;
        }
        let unit = Span {
            least_ns: arrival.margin_ns,
            most_ns: arrival.margin_ns,
        };
        let span = self.current.entry(arrival.stream).or_insert(unit);
        *span = Span::including(Some(*span), unit);
        let span = *span;
        self.swing_of_ns(&arrival.stream, span)
    }

    fn swing_of_ns(&self, stream: &StreamKey, span: Span) -> i64 {
        Span::including(self.previous.get(stream).copied(), span).width_ns()
    }

    fn swing_ns(&self) -> i64 {
        let recent = self.current.iter();
        let recent = recent.map(|(stream, span)| self.swing_of_ns(stream, *span));
        let earlier = self.previous.values().map(|span| span.width_ns());
        recent.chain(earlier).max().unwrap_or(0)
    }
}

/// Everything that starts over with a new setting.
#[derive(Default)]
struct Measured {
    windows: Windows,
    highest_swing_ns: i64,
    holding_ns: Option<f64>,
    lowest_margin_ns: Option<i64>,
}

#[derive(Default)]
struct State {
    config: OutputBufferConfig,
    measured: Measured,
    late_units: u64,
    last_log_ns: Option<i64>,
}

/// Shared timing statistics for the current settings and a cumulative late count.
pub struct OutputMeter(Mutex<State>);

impl OutputMeter {
    /// Start with no observations and the configured buffer setting.
    pub fn new(config: OutputBufferConfig) -> Self {
        Self(Mutex::new(State {
            config,
            ..State::default()
        }))
    }

    /// Publish an accepted setting for status before fan-out necessarily processes it.
    pub fn show(&self, config: OutputBufferConfig) {
        lock(&self.0).config = config;
    }

    /// Clear measurements on the fan-out thread when timing changes. Preserve the late count.
    pub fn restart(&self) {
        lock(&self.0).measured = Measured::default();
    }

    /// Record one arrival after the 5 s warm-up. Swing is always updated; holding time,
    /// minimum margin, and late counts update only when `is_buffered` is true. Returns
    /// whether a late unit is worth a line in the log.
    pub fn record(&self, arrival: &Arrival) -> bool {
        if arrival.now_ns < WARM_UP_NS {
            return false;
        }
        let state = &mut *lock(&self.0);
        let measured = &mut state.measured;
        let swing_ns = measured.windows.include(arrival);
        measured.highest_swing_ns = measured.highest_swing_ns.max(swing_ns);
        if !arrival.is_buffered {
            return false;
        }
        let margin_ns = arrival.margin_ns;
        if arrival.stream == StreamKey::Video(0) {
            let holding_ns = measured.holding_ns.unwrap_or(margin_ns as f64);
            let step_ns = (margin_ns as f64 - holding_ns) * HOLDING_SMOOTHING;
            measured.holding_ns = Some(holding_ns + step_ns);
        }
        let lowest_ns = measured.lowest_margin_ns.unwrap_or(margin_ns);
        measured.lowest_margin_ns = Some(lowest_ns.min(margin_ns));
        if margin_ns >= 0 {
            return false;
        }
        state.late_units += 1;
        let was_logged = |last: i64| arrival.now_ns - last < LOG_INTERVAL_NS;
        if state.last_log_ns.is_some_and(was_logged) {
            return false;
        }
        state.last_log_ns = Some(arrival.now_ns);
        true
    }

    /// Return milliseconds rounded to tenths. Holding time smooths the first video
    /// profile’s margin. The minimum is absent until a buffered observation after warm-up.
    pub fn status(&self) -> OutputBufferStatus {
        let state = lock(&self.0);
        let measured = &state.measured;
        OutputBufferStatus {
            enabled: state.config.enabled,
            ms: state.config.ms,
            holding_ms: to_ms(measured.holding_ns.unwrap_or(0.0)),
            lowest_margin_ms: measured.lowest_margin_ns.map(|ns| to_ms(ns as f64)),
            late_units_total: state.late_units,
            swing_ms: to_ms(measured.windows.swing_ns() as f64),
            highest_swing_ms: to_ms(measured.highest_swing_ns as f64),
        }
    }
}

fn to_ms(ns: f64) -> f64 {
    (ns / NS_PER_MS as f64 * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arrival(stream: StreamKey, at_s: i64, margin_ms: i64) -> Arrival {
        Arrival {
            now_ns: at_s * 1_000 * NS_PER_MS,
            stream,
            margin_ns: margin_ms * NS_PER_MS,
            is_buffered: false,
        }
    }

    fn held(at_s: i64, margin_ms: i64) -> Arrival {
        Arrival {
            is_buffered: true,
            ..arrival(StreamKey::Video(0), at_s, margin_ms)
        }
    }

    #[test]
    fn forgets_a_swing_after_a_minute_but_keeps_the_highest() {
        let meter = OutputMeter::new(OutputBufferConfig::default());
        let sound = |at_s, margin_ms| arrival(StreamKey::Audio(0), at_s, margin_ms);
        meter.record(&sound(1, -900));
        for second in 31..50 {
            meter.record(&sound(second, 230));
            // Always this much later than the sound, which is not a swing.
            meter.record(&arrival(StreamKey::Video(0), second, 90));
        }
        assert_eq!(meter.status().swing_ms, 0.0);
        meter.record(&sound(50, 40));
        meter.record(&sound(62, 230));
        assert_eq!(meter.status().swing_ms, 190.0);
        meter.record(&sound(93, 230));
        assert_eq!(meter.status().swing_ms, 0.0);
        assert_eq!(meter.status().highest_swing_ms, 190.0);
        assert_eq!(meter.status().holding_ms, 0.0);
        assert_eq!(meter.status().lowest_margin_ms, None);
    }

    #[test]
    fn counts_every_late_unit_and_logs_some() {
        let meter = OutputMeter::new(OutputBufferConfig::default());
        assert!(!meter.record(&held(10, 10)));
        assert!(meter.record(&held(11, -30)));
        assert!(!meter.record(&held(12, -20)));
        assert!(meter.record(&held(22, -20)));
        assert_eq!(meter.status().late_units_total, 3);
        assert_eq!(meter.status().lowest_margin_ms, Some(-30.0));
        meter.restart();
        assert_eq!(meter.status().lowest_margin_ms, None);
        assert_eq!(meter.status().late_units_total, 3);
    }

    #[test]
    fn the_highest_swing_is_the_highest_ever_shown() {
        let meter = OutputMeter::new(OutputBufferConfig::default());
        let mut noise = crate::stopwatch::noise(3);
        let mut highest = 0.0f64;
        for at_s in 6..400 {
            let stream = StreamKey::Audio(noise() as usize % 5);
            meter.record(&arrival(stream, at_s, i64::from(noise() % 1_000)));
            highest = highest.max(meter.status().swing_ms);
            assert_eq!(meter.status().highest_swing_ms, highest);
        }
        assert!(highest > 900.0);
    }
}
