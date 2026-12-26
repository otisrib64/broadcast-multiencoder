//! How evenly encoded units come out of the encoder, and whether the output buffer covers it.

use std::sync::Mutex;

use bme_core::{OutputBufferConfig, OutputBufferStatus};

use crate::program::lock;
use crate::timeline::NS_PER_MS;

/// Starting an encoder takes longer than any later frame.
const WARM_UP_NS: i64 = 5_000 * NS_PER_MS;
const HALF_WINDOW_NS: i64 = 30_000 * NS_PER_MS;
const LOG_INTERVAL_NS: i64 = 10_000 * NS_PER_MS;
/// About a second of video.
const HOLDING_SMOOTHING: f64 = 1.0 / 60.0;

/// One unit as it leaves the encoder, in nanoseconds.
pub struct Arrival {
    pub now_ns: i64,
    pub is_video: bool,
    /// Time left until the fixed moment at which the buffer releases it.
    pub margin_ns: i64,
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

#[derive(Default)]
struct Measured {
    config: OutputBufferConfig,
    window_started_ns: i64,
    window: Option<Span>,
    previous_window: Option<Span>,
    highest_swing_ns: i64,
    holding_ns: Option<f64>,
    lowest_margin_ns: Option<i64>,
    late_units: u64,
    last_log_ns: Option<i64>,
}

impl Measured {
    fn swing_ns(&self) -> i64 {
        let recent = self
            .window
            .map(|w| Span::including(self.previous_window, w));
        recent.or(self.previous_window).map_or(0, Span::width_ns)
    }

    /// Sound comes out in blocks of another length, so only pictures are compared.
    fn follow_video(&mut self, arrival: &Arrival) {
        if arrival.now_ns - self.window_started_ns >= HALF_WINDOW_NS {
            self.previous_window = self.window.take();
            self.window_started_ns = arrival.now_ns;
        }
        let margin_ns = arrival.margin_ns;
        let unit = Span {
            least_ns: margin_ns,
            most_ns: margin_ns,
        };
        self.window = Some(Span::including(self.window, unit));
        self.highest_swing_ns = self.highest_swing_ns.max(self.swing_ns());
        let holding_ns = self.holding_ns.unwrap_or(margin_ns as f64);
        self.holding_ns = Some(holding_ns + (margin_ns as f64 - holding_ns) * HOLDING_SMOOTHING);
    }
}

pub struct OutputMeter(Mutex<Measured>);

impl OutputMeter {
    pub fn new(config: OutputBufferConfig) -> Self {
        Self(Mutex::new(Measured {
            config,
            ..Measured::default()
        }))
    }

    /// Starts over, because units released by another rule do not compare.
    pub fn reconfigure(&self, config: OutputBufferConfig) {
        let mut measured = lock(&self.0);
        *measured = Measured {
            config,
            late_units: measured.late_units,
            last_log_ns: measured.last_log_ns,
            ..Measured::default()
        };
    }

    /// Returns whether a late unit is worth a line in the log.
    pub fn record(&self, arrival: &Arrival) -> bool {
        if arrival.now_ns < WARM_UP_NS {
            return false;
        }
        let mut measured = lock(&self.0);
        if arrival.is_video {
            measured.follow_video(arrival);
        }
        if !measured.config.enabled {
            return false;
        }
        let margin_ns = arrival.margin_ns;
        let lowest_ns = measured.lowest_margin_ns.unwrap_or(margin_ns);
        measured.lowest_margin_ns = Some(lowest_ns.min(margin_ns));
        if margin_ns >= 0 {
            return false;
        }
        measured.late_units += 1;
        let was_logged = |last: i64| arrival.now_ns - last < LOG_INTERVAL_NS;
        if measured.last_log_ns.is_some_and(was_logged) {
            return false;
        }
        measured.last_log_ns = Some(arrival.now_ns);
        true
    }

    pub fn status(&self) -> OutputBufferStatus {
        let measured = lock(&self.0);
        let holding_ns = measured.holding_ns.filter(|_| measured.config.enabled);
        OutputBufferStatus {
            enabled: measured.config.enabled,
            ms: measured.config.ms,
            holding_ms: to_ms(holding_ns.unwrap_or(0.0)),
            lowest_margin_ms: measured.lowest_margin_ns.map(|ns| to_ms(ns as f64)),
            late_units_total: measured.late_units,
            swing_ms: to_ms(measured.swing_ns() as f64),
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

    const ON: OutputBufferConfig = OutputBufferConfig {
        enabled: true,
        ms: 100,
    };

    fn picture(at_s: i64, margin_ms: i64) -> Arrival {
        Arrival {
            now_ns: at_s * 1_000 * NS_PER_MS,
            is_video: true,
            margin_ns: margin_ms * NS_PER_MS,
        }
    }

    #[test]
    fn forgets_a_swing_after_a_minute_but_keeps_the_highest() {
        let meter = OutputMeter::new(OutputBufferConfig::default());
        meter.record(&picture(1, -900));
        for second in 31..50 {
            meter.record(&picture(second, 230));
        }
        meter.record(&picture(50, 40));
        meter.record(&picture(62, 230));
        assert_eq!(meter.status().swing_ms, 190.0);
        meter.record(&picture(93, 230));
        assert_eq!(meter.status().swing_ms, 0.0);
        assert_eq!(meter.status().highest_swing_ms, 190.0);
        assert_eq!(meter.status().holding_ms, 0.0);
        assert_eq!(meter.status().lowest_margin_ms, None);
    }

    #[test]
    fn counts_every_late_unit_and_logs_some() {
        let meter = OutputMeter::new(ON);
        assert!(!meter.record(&picture(10, 10)));
        assert!(meter.record(&picture(11, -30)));
        assert!(!meter.record(&picture(12, -20)));
        assert!(meter.record(&picture(22, -20)));
        assert_eq!(meter.status().late_units_total, 3);
        assert_eq!(meter.status().lowest_margin_ms, Some(-30.0));
        meter.reconfigure(ON);
        assert_eq!(meter.status().lowest_margin_ms, None);
        assert_eq!(meter.status().late_units_total, 3);
    }
}
