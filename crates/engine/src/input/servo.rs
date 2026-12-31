//! Keeps decoded audio on the timestamps of its stream by resampling it slightly.
//!
//! Timestamps slide while the demuxer learns the sender's clock, and forever if that clock runs
//! at another speed. Video follows through the frame lock. Without this, audio would keep the
//! first timestamp it saw: a constant lip-sync error, then a jump once the mixer gives up.

use std::sync::LazyLock;

use bme_core::CANONICAL_AUDIO_SAMPLE_RATE_HZ;

const RATE: f64 = CANONICAL_AUDIO_SAMPLE_RATE_HZ as f64;
const NS_PER_SAMPLE: f64 = 1e9 / RATE;
/// Beyond this the stream really was interrupted, and catching up would take too long.
const RESTART_ERROR_NS: f64 = 100e6;
/// Allow a restart for smaller errors while the timing estimate settles.
const YOUNG_SAMPLES: usize = 2 * CANONICAL_AUDIO_SAMPLE_RATE_HZ as usize;
const YOUNG_ERROR_NS: f64 = 2e6;
/// The error decays with this time constant, within the speed limits below.
const TIME_CONSTANT_NS: f64 = 2e9;
/// 1.7 cents (hundredths of a semitone — inaudible) of pitch: enough for any real clock.
const FINE_SPEED: f64 = 0.001;
/// 8.6 cents, only while the error is large enough to be a lip-sync problem.
const COARSE_SPEED: f64 = 0.005;
const COARSE_ERROR_NS: f64 = 5e6;

// 32-tap Kaiser-windowed sinc filter: fractional-sample interpolation with low aliasing.
const HALF_TAPS: usize = 16;
const TAPS: usize = 2 * HALF_TAPS;
const PHASES: usize = 512;
const KAISER_BETA: f64 = 9.0;

/// Kaiser-windowed sinc, one row per fractional delay; rows are interpolated linearly.
static KERNEL: LazyLock<Vec<[f32; TAPS]>> = LazyLock::new(|| {
    let row = |phase: usize| {
        let fraction = phase as f64 / PHASES as f64;
        std::array::from_fn(|tap| {
            let distance = tap as f64 - (HALF_TAPS - 1) as f64 - fraction;
            (sinc(distance) * kaiser(distance / HALF_TAPS as f64)) as f32
        })
    };
    (0..=PHASES).map(row).collect()
});

fn sinc(x: f64) -> f64 {
    if x == 0.0 {
        return 1.0;
    }
    let angle = std::f64::consts::PI * x;
    angle.sin() / angle
}

fn kaiser(x: f64) -> f64 {
    let inside = (1.0 - x * x).max(0.0);
    bessel_i0(KAISER_BETA * inside.sqrt()) / bessel_i0(KAISER_BETA)
}

fn bessel_i0(x: f64) -> f64 {
    let mut term = 1.0;
    let mut sum = 1.0;
    for k in 1..40 {
        term *= (x / (2.0 * f64::from(k))).powi(2);
        sum += term;
    }
    sum
}

/// A block of sound with a continuous playback position until the next restart.
pub struct ServoBlock {
    /// Interleaved, same channels as the input.
    pub samples: Vec<f32>,
    /// Program running time of the first output frame, in nanoseconds.
    pub at_ns: i64,
    /// Presentation minus timestamp: positive when this audio plays late.
    pub shift_ns: i64,
    /// The block does not continue the previous one.
    pub is_restart: bool,
}

/// One per audio track and ingest session.
pub struct ClockServo {
    channels: usize,
    history: Vec<f32>,
    /// Read position in `history`, in frames.
    position: f64,
    anchor_ns: Option<i64>,
    produced: u64,
    age_samples: usize,
}

impl ClockServo {
    /// Start without a timestamp anchor. A zero channel count is treated as mono.
    pub fn new(channels: usize) -> Self {
        Self {
            channels: channels.max(1),
            history: Vec::new(),
            position: 0.0,
            anchor_ns: None,
            produced: 0,
            age_samples: 0,
        }
    }

    /// Feed complete interleaved 48 kHz frames on the decoder thread. The first frame
    /// is due at `at_ns` on the program clock. Resampling can change the frame count.
    /// Callers must pass a length divisible by `channels` (trailing samples stay in history and shift channel alignment on later calls).
    /// `is_settling`: the clock behind `at_ns` still jumps. Age alone does not tell after a stall,
    /// because the sound held back meanwhile arrives all at once.
    pub fn push(&mut self, samples: &[f32], at_ns: i64, is_settling: bool) -> ServoBlock {
        let error_ns = self
            .anchor_ns
            .map(|anchor| at_ns as f64 - self.next_input_ns(anchor));
        let limit_ns = if is_settling || self.age_samples < YOUNG_SAMPLES {
            YOUNG_ERROR_NS
        } else {
            RESTART_ERROR_NS
        };
        let followed = error_ns.filter(|error| error.abs() <= limit_ns);
        if followed.is_none() {
            self.restart(at_ns);
        }
        self.age_samples += samples.len() / self.channels;
        self.history.extend_from_slice(samples);
        let block_ns = self.output_ns(self.anchor_ns.unwrap_or(at_ns));
        ServoBlock {
            samples: self.resample(1.0 - correction(followed.unwrap_or(0.0))),
            at_ns: block_ns.round() as i64,
            shift_ns: -followed.unwrap_or(0.0).round() as i64,
            is_restart: followed.is_none(),
        }
    }

    fn restart(&mut self, at_ns: i64) {
        self.history = vec![0.0; (HALF_TAPS - 1) * self.channels];
        self.position = (HALF_TAPS - 1) as f64;
        self.anchor_ns = Some(at_ns);
        self.produced = 0;
    }

    fn output_ns(&self, anchor_ns: i64) -> f64 {
        anchor_ns as f64 + self.produced as f64 * NS_PER_SAMPLE
    }

    /// When the next input sample would play if nothing were corrected.
    fn next_input_ns(&self, anchor_ns: i64) -> f64 {
        let unread = (self.history.len() / self.channels) as f64 - self.position;
        self.output_ns(anchor_ns) + unread * NS_PER_SAMPLE
    }

    fn resample(&mut self, step: f64) -> Vec<f32> {
        let frames = self.history.len() / self.channels;
        let mut output = Vec::with_capacity(self.history.len());
        while self.position as usize + HALF_TAPS < frames {
            self.interpolate(&mut output);
            self.position += step;
            self.produced += 1;
        }
        let used = (self.position as usize).saturating_sub(HALF_TAPS - 1);
        self.history.drain(..used * self.channels);
        self.position -= used as f64;
        output
    }

    fn interpolate(&self, output: &mut Vec<f32>) {
        let index = self.position as usize;
        let phase = (self.position - index as f64) * PHASES as f64;
        let row = (phase as usize).min(PHASES - 1);
        let blend = (phase - row as f64) as f32;
        let (low, high) = (&KERNEL[row], &KERNEL[row + 1]);
        let first = (index + 1 - HALF_TAPS) * self.channels;
        let window = &self.history[first..first + TAPS * self.channels];
        let weights: [f32; TAPS] = std::array::from_fn(|n| low[n] + (high[n] - low[n]) * blend);
        for channel in 0..self.channels {
            let taps = window[channel..].iter().step_by(self.channels);
            output.push(taps.zip(&weights).map(|(sample, w)| sample * w).sum());
        }
    }
}

/// Fractional slowdown of the read step; positive when the stream is later than our output.
fn correction(error_ns: f64) -> f64 {
    let limit = if error_ns.abs() > COARSE_ERROR_NS {
        COARSE_SPEED
    } else {
        FINE_SPEED
    };
    (error_ns / TIME_CONSTANT_NS).clamp(-limit, limit)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK: usize = 1024;

    fn sine(hz: f64, seconds: f64) -> f32 {
        (0.5 * (std::f64::consts::TAU * hz * seconds).sin()) as f32
    }

    /// Feeds a tone whose stamps follow `stamp_ns`, and returns every output block.
    fn run(blocks: usize, hz: f64, stamp_ns: impl Fn(usize) -> f64) -> Vec<ServoBlock> {
        let mut servo = ClockServo::new(1);
        (0..blocks)
            .map(|n| {
                let tone: Vec<f32> = (0..BLOCK)
                    .map(|i| sine(hz, (n * BLOCK + i) as f64 / RATE))
                    .collect();
                servo.push(&tone, stamp_ns(n * BLOCK).round() as i64, false)
            })
            .collect()
    }

    /// Worst difference between the output and the tone as the sender's clock defines it.
    fn worst_error(blocks: &[ServoBlock], hz: f64, speed: f64) -> f32 {
        let samples = blocks.iter().flat_map(|block| {
            let start = block.at_ns as f64;
            let at = move |i: usize| (start + i as f64 * NS_PER_SAMPLE) / 1e9 / speed;
            block
                .samples
                .iter()
                .enumerate()
                .map(move |(i, s)| (s, at(i)))
        });
        samples.fold(0.0, |worst, (s, at)| worst.max((s - sine(hz, at)).abs()))
    }

    #[test]
    fn passes_audio_through_when_the_clocks_agree() {
        for hz in [997.0, 15_000.0] {
            let blocks = run(200, hz, |sample| sample as f64 * NS_PER_SAMPLE);
            assert!(blocks[0].is_restart && blocks[1..].iter().all(|b| !b.is_restart));
            let worst = worst_error(&blocks[1..], hz, 1.0);
            assert!(worst < 0.001, "{hz} Hz: {worst}");
        }
    }

    #[test]
    fn follows_a_drifting_sender_without_restarting() {
        for ppm in [-100.0, 50.0, 100.0] {
            let speed = 1.0 + ppm * 1e-6;
            let blocks = run(1_000, 100.0, |sample| sample as f64 * NS_PER_SAMPLE * speed);
            assert!(blocks[1..].iter().all(|b| !b.is_restart), "{ppm} ppm");
            // 0.3 ms of residual lag on a 100 Hz tone.
            let worst = worst_error(&blocks[700..], 100.0, speed);
            assert!(worst < 0.1, "{ppm} ppm: {worst}");
        }
    }

    #[test]
    fn output_is_continuous_while_correcting() {
        let slide = |sample: usize| if sample < 3 * 48_000 { 0.0 } else { 20e6 };
        let blocks = run(1_000, 100.0, |s| s as f64 * NS_PER_SAMPLE + slide(s));
        let mut expected_ns = blocks[0].at_ns as f64;
        let mut previous: Option<f32> = None;
        for block in &blocks {
            assert!((block.at_ns as f64 - expected_ns).abs() < 1.0);
            expected_ns += block.samples.len() as f64 * NS_PER_SAMPLE;
            for &sample in &block.samples {
                // The steepest step of this tone is 0.0066.
                assert!(previous.is_none_or(|p| (p - sample).abs() < 0.008));
                previous = Some(sample);
            }
        }
        let last = blocks.len() - 1;
        let stamp = (last * BLOCK) as f64 * NS_PER_SAMPLE + 20e6;
        let residual_ns = stamp - blocks[last].at_ns as f64;
        assert!(residual_ns.abs() < 2e6, "{residual_ns} ns");
    }

    #[test]
    fn follows_the_clock_at_once_while_it_settles_after_a_stall() {
        for (is_settling, expected_shift_ns) in [(true, 0), (false, -40_000_000)] {
            let mut servo = ClockServo::new(1);
            let tone = vec![0.1; BLOCK];
            let stamp = |n: usize| (n * BLOCK) as f64 * NS_PER_SAMPLE;
            for n in 0..200 {
                servo.push(&tone, stamp(n).round() as i64, false);
            }
            let settled = servo.push(&tone, (stamp(200) + 40e6).round() as i64, is_settling);
            assert_eq!(settled.is_restart, is_settling);
            assert!((settled.shift_ns - expected_shift_ns).abs() < 1_000);
        }
    }

    #[test]
    fn restarts_on_an_interruption_and_while_the_session_is_young() {
        let cases = [("young slide", 20, 14e6), ("interruption", 400, 400e6)];
        for (name, at_block, jump_ns) in cases {
            let stamp = |s: usize| {
                let jump = if s >= at_block * BLOCK { jump_ns } else { 0.0 };
                s as f64 * NS_PER_SAMPLE + jump
            };
            let blocks = run(at_block + 5, 100.0, stamp);
            let restarts: Vec<usize> = (0..blocks.len())
                .filter(|&n| blocks[n].is_restart)
                .collect();
            assert_eq!(restarts, [0, at_block], "{name}");
            let expected = stamp(at_block * BLOCK).round() as i64;
            assert_eq!(blocks[at_block].at_ns, expected, "{name}");
        }
    }
}
