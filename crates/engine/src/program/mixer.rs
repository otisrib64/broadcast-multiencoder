//! Route decoded sound onto the bus, the shared set of program channels.
//! Each destination track mixes those channels to stereo with gradual gain
//! changes. Samples are interleaved f32 at 48 kHz throughout.

use bme_core::{AudioGainMatrix, TrackMapping, CANONICAL_AUDIO_SAMPLE_RATE_HZ};

/// `(source channel, bus channel)`, both zero-based.
pub type Route = (usize, usize);

/// Copies routed source channels into a silent interleaved bus block.
/// Out-of-range routes are ignored; `input_channels` should be at least 1.
pub fn route_to_bus(
    input: &[f32],
    input_channels: usize,
    routes: &[Route],
    bus_channels: usize,
) -> Vec<f32> {
    let frames = input.len() / input_channels.max(1);
    let mut bus = vec![0.0; frames * bus_channels];
    let valid = |&&(from, to): &&Route| from < input_channels && to < bus_channels;
    for &(from, to) in routes.iter().filter(valid) {
        for frame in 0..frames {
            bus[frame * bus_channels + to] = input[frame * input_channels + from];
        }
    }
    bus
}

#[derive(Debug, Clone, Copy)]
struct Cell {
    input: usize,
    output: usize,
    gain: f32,
    target: f32,
    step: f32,
    ramp_samples_left: u32,
}

impl Cell {
    fn ramp_to(&mut self, target: f32, ramp_ms: u32) {
        let ramp_samples = ramp_ms * (CANONICAL_AUDIO_SAMPLE_RATE_HZ / 1000);
        self.target = target;
        if ramp_samples == 0 {
            self.gain = target;
        }
        self.step = (target - self.gain) / ramp_samples.max(1) as f32;
        self.ramp_samples_left = ramp_samples;
    }

    fn advance(&mut self) -> f32 {
        if self.ramp_samples_left > 0 {
            self.ramp_samples_left -= 1;
            // From the target back: adding a tiny step to the gain can round to no change at all.
            self.gain = self.target - self.step * self.ramp_samples_left as f32;
        }
        self.gain
    }
}

/// Stereo mix of the discrete bus for one destination track.
pub struct TrackMixer {
    cells: Vec<Cell>,
}

fn db_to_linear(gain_db: f64) -> f32 {
    10f64.powf(gain_db / 20.0) as f32
}

impl TrackMixer {
    /// Apply a validated mapping immediately, before the first block.
    pub fn new(mapping: &TrackMapping) -> Self {
        let mut mixer = Self { cells: Vec::new() };
        mixer.remap(mapping, 0);
        mixer
    }

    /// Crossfades to a whole new mapping. It must already be validated (1-based channels).
    pub fn remap(&mut self, mapping: &TrackMapping, ramp_ms: u32) {
        self.cells.retain(|c| c.gain != 0.0 || c.target != 0.0);
        for cell in &mut self.cells {
            cell.ramp_to(0.0, ramp_ms);
        }
        for (output, side) in [&mapping.left, &mapping.right].into_iter().enumerate() {
            for contribution in side {
                let target = db_to_linear(contribution.gain_db);
                self.cell_mut(usize::from(contribution.channel) - 1, output)
                    .ramp_to(target, ramp_ms);
            }
        }
    }

    fn cell_mut(&mut self, input: usize, output: usize) -> &mut Cell {
        let found = self
            .cells
            .iter()
            .position(|c| c.input == input && c.output == output);
        let index = found.unwrap_or_else(|| {
            self.cells.push(Cell {
                input,
                output,
                gain: 0.0,
                target: 0.0,
                step: 0.0,
                ramp_samples_left: 0,
            });
            self.cells.len() - 1
        });
        &mut self.cells[index]
    }

    /// Schedules a linear ramp to the new gain. The update must already be validated
    /// (1-based input channel, output channel 1 or 2).
    pub fn apply(&mut self, update: &AudioGainMatrix) {
        let target = if update.muted {
            0.0
        } else {
            db_to_linear(update.gain_db)
        };
        self.cell_mut(
            usize::from(update.input_channel) - 1,
            usize::from(update.output_channel) - 1,
        )
        .ramp_to(target, update.ramp_ms);
    }

    #[cfg(test)]
    fn mix(&mut self, bus: &[f32], channels: usize) -> (Vec<f32>, u64) {
        let mut out = Vec::new();
        let clipped = self.mix_into(bus, channels, &mut out);
        (out, clipped)
    }

    /// Replace the stereo output and return the count of samples clamped to full scale
    /// or replaced with silence because they were NaN.
    pub fn mix_into(&mut self, bus: &[f32], bus_channels: usize, stereo: &mut Vec<f32>) -> u64 {
        let frames = bus.len() / bus_channels.max(1);
        stereo.clear();
        stereo.resize(frames * 2, 0.0);
        let is_heard = |c: &Cell| c.gain != 0.0 || c.ramp_samples_left > 0;
        // A muted channel must not spoil the others with a NaN, which zero times NaN still is.
        for cell in self
            .cells
            .iter_mut()
            .filter(|c| c.input < bus_channels && is_heard(c))
        {
            for frame in 0..frames {
                let sample = bus[frame * bus_channels + cell.input];
                let gain = cell.advance();
                if gain != 0.0 {
                    stereo[frame * 2 + cell.output] += sample * gain;
                }
            }
        }
        let mut clipped = 0;
        for sample in stereo {
            if sample.is_nan() {
                // The AAC encoder answers NaN with an error, which would end the whole program.
                clipped += 1;
                *sample = 0.0;
            } else if sample.abs() > 1.0 {
                clipped += 1;
                *sample = sample.clamp(-1.0, 1.0);
            }
        }
        clipped
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bme_core::ChannelContribution;

    fn contributions(cells: &[(u16, f64)]) -> Vec<ChannelContribution> {
        cells
            .iter()
            .map(|&(channel, gain_db)| ChannelContribution { channel, gain_db })
            .collect()
    }

    fn track(left: &[(u16, f64)], right: &[(u16, f64)]) -> TrackMapping {
        TrackMapping {
            left: contributions(left),
            right: contributions(right),
        }
    }

    fn mixer(left: &[(u16, f64)], right: &[(u16, f64)]) -> TrackMixer {
        TrackMixer::new(&track(left, right))
    }

    fn update(gain_db: f64, muted: bool, ramp_ms: u32) -> AudioGainMatrix {
        AudioGainMatrix {
            destination_id: "d".into(),
            track: 0,
            input_channel: 1,
            output_channel: 1,
            gain_db,
            muted,
            ramp_ms,
        }
    }

    #[test]
    fn routes_only_mapped_channels_and_ignores_missing_ones() {
        let input = [0.1, 0.2, 0.3, 0.4];
        let bus = route_to_bus(&input, 2, &[(1, 0), (0, 2), (5, 1), (0, 9)], 3);
        assert_eq!(bus, [0.2, 0.0, 0.1, 0.4, 0.0, 0.3]);
    }

    #[test]
    fn sums_weighted_channels_per_side() {
        let mut m = mixer(&[(1, 0.0), (3, -6.0206)], &[(2, 0.0)]);
        let (out, clipped) = m.mix(&[0.2, 0.3, 0.4], 3);
        assert!((out[0] - 0.4).abs() < 1e-5 && (out[1] - 0.3).abs() < 1e-6);
        assert_eq!(clipped, 0);
    }

    #[test]
    fn counts_hard_clipping_at_full_scale() {
        let mut m = mixer(&[(1, 6.0)], &[(1, 0.0)]);
        assert_eq!(m.mix(&[0.9, -0.9], 1), (vec![1.0, 0.9, -1.0, -0.9], 2));
    }

    #[test]
    fn ramps_without_steps_larger_than_the_slope_and_lands_exactly() {
        let mut m = mixer(&[(1, 0.0)], &[]);
        m.apply(&update(0.0, true, 10));
        let (out, _) = m.mix(&vec![1.0; 600], 1);
        let left: Vec<f32> = out.iter().step_by(2).copied().collect();
        let worst = left
            .windows(2)
            .map(|w| (w[0] - w[1]).abs())
            .fold(0.0, f32::max);
        assert!(worst < 1.0 / 480.0 * 1.01, "worst step {worst}");
        assert_eq!(left[599], 0.0);
        m.apply(&update(0.0, false, 0));
        assert_eq!(m.mix(&[1.0], 1).0[0], 1.0);
    }

    #[test]
    fn crossfades_to_a_new_mapping_without_a_dip_or_a_leftover() {
        let mut m = mixer(&[(1, 0.0)], &[(2, 0.0)]);
        m.remap(&track(&[(3, 0.0)], &[(1, 0.0)]), 10);
        // The same signal on every channel: only a badly timed crossfade changes the level.
        let (out, _) = m.mix(&vec![0.5; 480 * 3], 3);
        assert!(out.iter().all(|s| (s - 0.5).abs() < 1e-4));
        assert_eq!(m.mix(&[0.1, 0.2, 0.3], 3).0, [0.3, 0.1]);
        m.remap(&track(&[], &[]), 0);
        assert_eq!(m.mix(&[0.1, 0.2, 0.3], 3).0, [0.0, 0.0]);
    }

    #[test]
    fn lands_on_the_target_even_when_the_ramp_step_is_below_float_resolution() {
        for (from_db, to_db) in [(0.0, -0.02), (12.0, 11.9), (-0.02, 0.0)] {
            let mut m = mixer(&[(1, from_db)], &[]);
            m.apply(&update(to_db, false, 5_000));
            m.mix(&vec![0.1; 240_000], 1);
            assert_eq!(m.mix(&[0.1], 1).0[0], 0.1 * db_to_linear(to_db), "{to_db}");
        }
    }

    #[test]
    fn never_hands_the_encoder_a_sample_it_would_reject() {
        let mut m = mixer(&[(1, 24.0), (2, 24.0)], &[(1, 0.0)]);
        for bus in [
            [f32::NAN, 0.0],
            [f32::INFINITY, f32::NEG_INFINITY],
            [f32::MAX, f32::MIN],
        ] {
            let (out, clipped) = m.mix(&bus, 2);
            assert!(out.iter().all(|s| s.abs() <= 1.0), "{bus:?} -> {out:?}");
            assert!(clipped > 0);
        }
    }

    #[test]
    fn keeps_a_muted_channel_with_garbage_out_of_the_mix() {
        let mut m = mixer(&[(1, 0.0), (2, 0.0)], &[]);
        m.apply(&update(0.0, true, 0));
        assert_eq!(m.mix(&[f32::NAN, 0.5], 2), (vec![0.5, 0.0], 0));
        m.apply(&update(0.0, true, 500));
        assert_eq!(m.mix(&[f32::NAN, 0.5], 2), (vec![0.5, 0.0], 0));
    }
}
