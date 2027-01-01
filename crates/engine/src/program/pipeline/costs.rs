//! What one audio block costs at each step on the bus thread. 46.875 blocks make a second.

use std::hint::black_box;

use bme_core::{ChannelContribution, TrackMapping};

use super::*;
use crate::stopwatch::{cost, noise};

#[test]
#[ignore = "a measurement, not a check"]
fn cost_of_one_audio_block() {
    gst::init().unwrap();
    let mut noise = noise(7);
    let bus: Vec<f32> = (0..16 * 1024)
        .map(|_| (noise() as f32 / u32::MAX as f32 - 0.5) * 0.5)
        .collect();
    let buffer = f32_buffer(&bus);
    cost("read_f32, 16 channels", 2_000, || {
        black_box(read_f32(&buffer));
    });
    let mut peaks = [0.0; 16];
    cost("measure_peaks, 16 channels", 2_000, || {
        measure_peaks(black_box(&bus), &mut peaks);
    });
    for channels_per_side in [1u16, 2, 8] {
        let side = |first: u16| {
            let channels = (0..channels_per_side).map(|n| first + 2 * n);
            let heard = |channel| ChannelContribution {
                channel,
                gain_db: -6.0,
            };
            channels.map(heard).collect()
        };
        let mut mixer = TrackMixer::new(&TrackMapping {
            left: side(1),
            right: side(2),
        });
        let mut stereo = Vec::new();
        let label = format!("mix_into, {channels_per_side} channels per side");
        cost(&label, 5_000, || {
            black_box(mixer.mix_into(black_box(&bus), 16, &mut stereo));
        });
    }
    cost("f32_buffer, stereo", 5_000, || {
        black_box(f32_buffer(black_box(&bus[..2048])));
    });
    // Not per destination: once per input track, whatever the number of outputs.
    let mut servo = crate::input::servo::ClockServo::new(2);
    let mut at_ns = 0;
    cost("ClockServo, one stereo input track", 1_000, || {
        black_box(servo.push(black_box(&bus[..2048]), at_ns, false));
        at_ns += 21_333_333;
    });
}
