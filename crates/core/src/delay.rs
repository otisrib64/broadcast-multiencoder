//! Per-stream encoded delay and output-buffer configuration, with bounds validation.
//!
//! `bme-engine`'s `Fanout` thread applies these settings to *encoded* access units
//! (single compressed video or audio frames) before delivery to destinations. Holding
//! compressed bytes instead of raw video keeps a 10 s delay in megabytes, not gigabytes.

use serde::{Deserialize, Serialize};

use crate::error::CoreError;

/// Upper bound on configurable per-stream delay (10 s) to keep the delay line bounded.
pub const MAX_DELAY_MS: u32 = 10_000;

/// Independent configurable audio and video delays for a program (milliseconds).
///
/// Applied by `Fanout` to *encoded* access units, so 10 s of 1080p59.94 costs megabytes
/// (6 Mbps x 10 s = 7.5 MB) instead of the 1.8 GB raw frames would need. Changing delays online
/// inserts silent AAC frames across the forward gap on audio (video leaves a timestamp gap) when
/// lengthened, or drops units until Decoding Timestamp (DTS) passes the last sent timestamp
/// (resuming video on a keyframe) when shortened; queued units are never overtaken.
///
/// Warning: because of `#[serde(default)]`, omitting `video_ms` or `audio_ms` in
/// `PATCH /api/v1/programs/{id}/delays` resets the omitted field to `0` (full replacement).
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
    /// Relative A/V shift; positive delays audio relative to video.
    pub fn net_av_offset_ms(self) -> i64 {
        i64::from(self.audio_ms) - i64::from(self.video_ms)
    }
}

const DEFAULT_OUTPUT_BUFFER_MS: u32 = 50;
/// Less would not cover the usual encoding time; more is a delay, not a buffer.
const OUTPUT_BUFFER_MS: std::ops::RangeInclusive<u32> = 20..=2_000;

/// Holds encoded sound and picture until a fixed time after their timestamp, so that neither a
/// late input nor a slow moment of the encoder changes the pace of the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputBufferConfig {
    pub enabled: bool,
    /// Extra margin (ms) for encoding jitter and stalls. Also adds the input reserve (wait window
    /// for late input frames) and frames reordered by the encoder (B-frames).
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
