//! The engine holds compressed sound and picture before sending them to outputs.
//! At 6 Mbit/s, ten seconds of video takes about 7.5 MB in this queue.

use serde::{Deserialize, Serialize};

use crate::error::CoreError;

pub const MAX_DELAY_MS: u32 = 10_000;

/// Extra wait in milliseconds for sound and picture. Increasing the delay inserts
/// silence for sound and leaves a gap in picture timestamps. Reducing it skips
/// frames until decode time moves past the last frame sent. Video then needs
/// a keyframe, a picture a receiver can decode on its own.
/// PATCH replaces both values. An omitted delay becomes zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DelayConfig {
    /// Delay added to encoded video streams (ms, `0..=MAX_DELAY_MS`).
    #[serde(default)]
    pub video_ms: u32,
    /// Delay added to encoded audio tracks (ms, `0..=MAX_DELAY_MS`).
    #[serde(default)]
    pub audio_ms: u32,
}

impl DelayConfig {
    /// Positive values mean sound plays later relative to the picture.
    pub fn net_av_offset_ms(self) -> i64 {
        i64::from(self.audio_ms) - i64::from(self.video_ms)
    }
}

const DEFAULT_OUTPUT_BUFFER_MS: u32 = 50;
const OUTPUT_BUFFER_MS: std::ops::RangeInclusive<u32> = 20..=2_000;

/// Schedule encoded frames by timestamp to smooth short variations in delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputBufferConfig {
    pub enabled: bool,
    /// Extra time in ms for uneven encoding. The engine also budgets for late
    /// input and for pictures the encoder must put in a different order.
    #[serde(default = "default_output_buffer_ms")]
    pub ms: u32,
}

fn default_output_buffer_ms() -> u32 {
    DEFAULT_OUTPUT_BUFFER_MS
}

impl Default for OutputBufferConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            ms: DEFAULT_OUTPUT_BUFFER_MS,
        }
    }
}

impl OutputBufferConfig {
    /// Checks that `ms` is within `20..=2_000`, even when `enabled` is `false`.
    pub fn validate(self) -> Result<(), CoreError> {
        if OUTPUT_BUFFER_MS.contains(&self.ms) {
            return Ok(());
        }
        Err(CoreError::invalid_field(
            "output_buffer.ms",
            format!("must be in {OUTPUT_BUFFER_MS:?}"),
        ))
    }
}

/// Validates independent video and audio delays against the delay-line bound.
pub fn validate_delays(cfg: DelayConfig) -> Result<(), CoreError> {
    for (stream, delay_ms) in [("video", cfg.video_ms), ("audio", cfg.audio_ms)] {
        if delay_ms > MAX_DELAY_MS {
            return Err(CoreError::InvalidDelayMs {
                stream,
                delay_ms,
                max_ms: MAX_DELAY_MS,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_delays_up_to_the_bound_and_rejects_beyond() {
        let cases = [
            (0, 0, None),
            (MAX_DELAY_MS, MAX_DELAY_MS, None),
            (MAX_DELAY_MS + 1, 0, Some("video")),
            (0, MAX_DELAY_MS + 1, Some("audio")),
        ];
        for (video_ms, audio_ms, rejected) in cases {
            let actual = match validate_delays(DelayConfig { video_ms, audio_ms }) {
                Err(CoreError::InvalidDelayMs { stream, .. }) => Some(stream),
                _ => None,
            };
            assert_eq!(actual, rejected);
        }
    }

    #[test]
    fn keeps_the_output_buffer_off_and_within_bounds() {
        assert!(!OutputBufferConfig::default().enabled);
        for (ms, is_valid) in [(19, false), (20, true), (2_000, true), (2_001, false)] {
            let buffer = OutputBufferConfig { enabled: true, ms };
            assert_eq!(buffer.validate().is_ok(), is_valid, "{ms}");
        }
    }

    #[test]
    fn reports_signed_relative_offset() {
        let delays = DelayConfig {
            video_ms: 120,
            audio_ms: 45,
        };
        assert_eq!(delays.net_av_offset_ms(), -75);
    }
}
